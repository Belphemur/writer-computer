//! One run, from the request to the report (module doc in `mod.rs`).

use super::policy::{Policy, Reads, Sandbox, Wrapped};
use super::stage::{self, Work};
use super::{deps, envs, toolchain, Error, Limits, Request, Settings, Toolchain};
use crate::features::scope::Spawner;
use crate::process_run::{self, Finished, Keep, RunError, RunOptions};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Everything a run needs from the outside: injected so a test runs with a fake interpreter and a
/// fake sandbox, and the app's settings and environment stay the caller's.
pub struct Context<'a> {
    pub settings: Settings,
    /// Writer's app data folder; this engine owns `python/` in it (cache, environments, runs).
    pub data_dir: PathBuf,
    /// The vault's canonical root: the only place listed files come from.
    pub vault_root: PathBuf,
    /// The agent's child environment (`agent::env::child_env`: secrets stripped). Only a few
    /// names of it reach a run (`narrow`).
    pub env: Vec<(String, String)>,
    /// Looks a program up (`plugin_env::which`).
    pub find: &'a dyn Fn(&str) -> Option<PathBuf>,
    pub sandbox: &'a dyn Sandbox,
    /// Starts the processes (the app's feature scope, or `Spawner::detached()` for the CLI).
    pub spawner: &'a Spawner,
    pub limits: Limits,
    /// Decides a run that names secrets and reads their values; `None`: such a run is refused.
    pub secrets: Option<&'a dyn super::secrets::Approver>,
    /// The approver also decides this run when it names no secret (an agent's online run: the app's
    /// card, no value). Asked for explicitly, never inferred from the approver or the network; with
    /// no approver such a run is refused.
    pub ask: bool,
}

/// The result of a script that ran.
#[derive(Debug)]
pub struct Report {
    /// `None`: the timeout or a signal ended it.
    pub exit: Option<i32>,
    pub timed_out: bool,
    pub timeout: Duration,
    pub duration: Duration,
    pub stdout: String,
    pub stderr: String,
    /// Bytes left out of the middle of the streams.
    pub cut: u64,
    /// The time the dependencies took to install, when this run had to (not for a cached set).
    pub installed: Option<Duration>,
}

impl Report {
    pub fn succeeded(&self) -> bool {
        self.exit == Some(0) && !self.timed_out
    }

    /// The text the agent reads: how it ended, then stdout and stderr when they have anything.
    pub fn render(&self) -> String {
        let how = if self.timed_out {
            format!(
                "timed out after {} s and was stopped",
                self.timeout.as_secs()
            )
        } else {
            match self.exit {
                Some(code) => format!("exit {code}"),
                None => "stopped by the system (memory or file-size limit)".to_string(),
            }
        };
        let mut out = format!("{how} ({:.1} s", self.duration.as_secs_f32());
        if let Some(i) = self.installed {
            out.push_str(&format!(
                ", dependencies installed in {:.1} s",
                i.as_secs_f32()
            ));
        }
        out.push_str(")\n");
        for (title, body) in [("stdout", &self.stdout), ("stderr", &self.stderr)] {
            if !body.is_empty() {
                out.push_str(&format!("--- {title} ---\n{body}"));
                if !body.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
        if self.stdout.is_empty() && self.stderr.is_empty() {
            out.push_str("(no output)\n");
        }
        if self.cut > 0 {
            out.push_str(&format!(
                "[{} bytes were cut from the middle of the output]\n",
                self.cut
            ));
        }
        out
    }
}

/// The names of the agent's environment a run keeps: the locale and the time zone.
fn narrow(env: &[(String, String)]) -> Vec<(String, String)> {
    env.iter()
        .filter(|(k, _)| matches!(k.as_str(), "LANG" | "LANGUAGE" | "TZ") || k.starts_with("LC_"))
        .cloned()
        .collect()
}

/// What `uv` needs from the person's environment to reach its index: a proxy and certificates.
/// Never an index URL (it can hold a password) and never the script's.
fn network_vars(env: &[(String, String)]) -> Vec<(String, String)> {
    const NAMES: &[&str] = &[
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "all_proxy",
        "ssl_cert_file",
        "ssl_cert_dir",
    ];
    env.iter()
        .filter(|(k, _)| NAMES.contains(&k.to_ascii_lowercase().as_str()))
        .cloned()
        .collect()
}

fn pair(k: &str, v: impl AsRef<str>) -> (String, String) {
    (k.to_string(), v.as_ref().to_string())
}

fn lossy(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The home of everything a run does: its folder is `HOME`, `TMPDIR` and every cache.
fn home_vars(work: &Work) -> Vec<(String, String)> {
    vec![
        pair("HOME", lossy(&work.dir)),
        pair("TMPDIR", lossy(&work.tmp())),
        pair("XDG_CACHE_HOME", lossy(&work.dir.join("cache"))),
        pair("XDG_CONFIG_HOME", lossy(&work.dir.join("config"))),
        pair("MPLCONFIGDIR", lossy(&work.dir.join("mpl"))),
        pair("NO_COLOR", "1"),
    ]
}

/// Every variable name a run's environment sets itself, for the test that keeps
/// `shared/secret-rules.json` (`reservedNames`) in step: a secret under one of them would
/// override Writer's own value.
#[cfg(test)]
pub fn env_names_set_by_the_sandbox() -> Vec<String> {
    // never dropped: `Work` removes its folder
    let work = std::mem::ManuallyDrop::new(Work {
        dir: PathBuf::from("/nowhere"),
    });
    let mut names: Vec<String> = home_vars(&work).into_iter().map(|(k, _)| k).collect();
    names.extend(
        [
            "MPLBACKEND",
            "PYTHONUNBUFFERED",
            "PATH",
            "DEVELOPER_DIR",
            "UV_CACHE_DIR",
            "UV_NO_CONFIG",
            "UV_PYTHON_DOWNLOADS",
            "UV_LINK_MODE",
            "UV_NO_PROGRESS",
            "LANG",
            "LANGUAGE",
            "TZ",
            "LC_ALL",
        ]
        .map(String::from),
    );
    names
}

#[cfg(unix)]
fn limit(cmd: &mut Command, limits: &Limits) {
    use std::os::unix::process::CommandExt;
    let (memory, file) = (limits.memory, limits.file);
    // SAFETY: only `setrlimit`, which is async-signal-safe, runs between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            let set = |resource, value: u64| {
                let l = libc::rlimit {
                    rlim_cur: value as libc::rlim_t,
                    rlim_max: value as libc::rlim_t,
                };
                libc::setrlimit(resource, &l);
            };
            set(libc::RLIMIT_CORE, 0);
            set(libc::RLIMIT_FSIZE, file);
            // macOS ignores the address-space limit; Linux enforces it
            #[cfg(target_os = "linux")]
            set(libc::RLIMIT_AS, memory);
            let _ = memory;
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn limit(_: &mut Command, _: &Limits) {}

/// Runs a wrapped program to its end. `limits`: the script's, `None` for the install phase.
fn exec(
    spawner: &Spawner,
    wrapped: Wrapped,
    cwd: &Path,
    env: Vec<(String, String)>,
    timeout: Duration,
    max_out: u64,
    limits: Option<&Limits>,
) -> Result<Finished, Error> {
    let mut cmd = Command::new(&wrapped.program);
    cmd.args(&wrapped.args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(l) = limits {
        limit(&mut cmd, l);
    }
    // Landlock confines the child itself, just before it executes
    if let Some(plan) = &wrapped.confine {
        super::landlock_sandbox::confine(&mut cmd, plan).map_err(Error::NoSandbox)?;
    }
    let opts = RunOptions::new(timeout)
        .max_out(max_out)
        .kill_group_on_exit();
    process_run::run_to_end(spawner, cmd, &opts, Keep::Ends).map_err(|e| match e {
        RunError::Absent => Error::Io("the sandbox or interpreter program is missing".into()),
        RunError::Timeout => Error::Io("timed out".into()),
        RunError::Cancelled => Error::Io("cancelled".into()),
        RunError::Io(k) => Error::Io(k),
    })
}

/// The folder that holds an interpreter's files: `<prefix>/bin/python` gives `<prefix>`, through
/// symlinks (a virtual environment's `python` points at the real one). The run may read all of it,
/// so a prefix that is, or holds, the home folder, the vault, Writer's data or `/` (a `python3`
/// dropped straight into a home folder) is refused: the sandbox would open them.
fn interpreter_root(ctx: &Context, python: &Path) -> Result<PathBuf, Error> {
    let real = python.canonicalize().map_err(Error::from)?;
    let root = real
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::BadBinary(format!("{} has no prefix folder", python.display())))?;
    let home = ctx
        .env
        .iter()
        .find(|(k, _)| k == "HOME")
        .map(|(_, v)| PathBuf::from(v))
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .and_then(|h| h.canonicalize().ok());
    let guarded = [
        home,
        ctx.vault_root.canonicalize().ok(),
        ctx.data_dir.canonicalize().ok(),
    ];
    let opens = |p: &Path| p.starts_with(&root);
    if root.parent().is_none() || guarded.iter().flatten().any(|p| opens(p)) {
        return Err(Error::BadBinary(format!(
            "{}: its folder ({}) would give scripts your home folder, vault or Writer's data; use an interpreter installed in its own folder (a venv, Homebrew, /usr/bin)",
            python.display(),
            root.display()
        )));
    }
    Ok(root)
}

/// The last lines of what uv said, for an error message.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim().lines().collect();
    lines[lines.len().saturating_sub(8)..].join("\n")
}

/// The environment for `deps` under `base`, built when it is not there: `(folder, install time)`.
/// Phase one of a run, and the only one with network (module doc).
fn ensure_env(
    ctx: &Context,
    uv: &Path,
    deps: &[String],
    base: &Path,
    work: &Work,
) -> Result<(PathBuf, Option<Duration>), Error> {
    let envs = base.join("envs");
    let cache = base.join("uv-cache");
    for d in [&envs, &cache] {
        fs::create_dir_all(d).map_err(Error::from)?;
    }
    let key = envs::key(deps);
    let dir = envs.join(&key);
    if envs::ready(&dir) {
        envs::touch(&dir);
        return Ok((dir, None));
    }
    let started = Instant::now();
    let tmp = envs.join(format!("{key}.tmp-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&tmp).map_err(Error::from)?;
    let built = build_env(ctx, uv, deps, &tmp, &cache, work);
    if let Err(e) = built {
        let _ = fs::remove_dir_all(&tmp);
        log::warn!("python environment failed");
        return Err(e);
    }
    fs::write(tmp.join(".ready"), "").map_err(Error::from)?;
    if envs::ready(&dir) {
        // a concurrent run made the same environment first: use its
        let _ = fs::remove_dir_all(&tmp);
    } else {
        // what is there is unusable (its interpreter went away): out of the way, then the swap
        envs::clear_stale(&dir)?;
        fs::rename(&tmp, &dir).map_err(Error::from)?;
    }
    envs::trim(
        &envs,
        &dir,
        ctx.limits.max_envs,
        ctx.limits.max_env_bytes,
        ctx.limits.env_grace,
    );
    let took = started.elapsed();
    log::info!(
        "python environment built: deps={} ms={}",
        deps.len(),
        took.as_millis()
    );
    Ok((dir, Some(took)))
}

fn build_env(
    ctx: &Context,
    uv: &Path,
    deps: &[String],
    env_dir: &Path,
    cache: &Path,
    work: &Work,
) -> Result<(), Error> {
    let policy = Policy {
        reads: Reads::Everything,
        writes: vec![env_dir.to_path_buf(), cache.to_path_buf(), work.dir.clone()],
        network: true,
        cwd: work.dir.clone(),
    };
    let path = ctx
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let mut env = narrow(&ctx.env);
    env.extend(network_vars(&ctx.env));
    env.extend(home_vars(work));
    env.extend([
        pair("PATH", path),
        pair("UV_CACHE_DIR", lossy(cache)),
        pair("UV_NO_CONFIG", "1"),
        pair("UV_PYTHON_DOWNLOADS", "never"),
        pair("UV_LINK_MODE", "clone"),
        pair("UV_NO_PROGRESS", "1"),
    ]);
    let os = |s: &str| OsString::from(s);
    let mut steps: Vec<Vec<OsString>> = vec![vec![
        os("venv"),
        env_dir.into(),
        os("--python-preference"),
        os("system"),
    ]];
    if !deps.is_empty() {
        let requirements = work.dir.join("requirements.txt");
        fs::write(&requirements, deps.join("\n") + "\n").map_err(Error::from)?;
        steps.push(vec![
            os("pip"),
            os("install"),
            os("--python"),
            envs::python(env_dir).into(),
            os("--no-build"),
            os("-r"),
            requirements.into(),
        ]);
    }
    for args in steps {
        let wrapped = ctx
            .sandbox
            .wrap(&policy, uv, &args)
            .map_err(Error::NoSandbox)?;
        let done = exec(
            ctx.spawner,
            wrapped,
            &work.dir,
            env.clone(),
            ctx.limits.install_timeout,
            ctx.limits.max_out,
            None,
        )?;
        if done.timed_out {
            return Err(Error::Install(format!(
                "uv took longer than {} s",
                ctx.limits.install_timeout.as_secs()
            )));
        }
        if done.output.code != Some(0) {
            return Err(Error::Install(tail(&format!(
                "{}\n{}",
                done.output.stdout, done.output.stderr
            ))));
        }
    }
    Ok(())
}

/// Run one request: the whole of the module doc.
pub fn run(ctx: &Context, req: &Request) -> Result<Report, Error> {
    let requirements = deps::merge(&req.code, &req.dependencies)?;
    let chosen = toolchain::select(
        ctx.settings.binary.as_deref(),
        ctx.find,
        !requirements.is_empty(),
    )?;
    let base = ctx.data_dir.join("python");
    fs::create_dir_all(&base).map_err(Error::from)?;
    let base = base.canonicalize().map_err(Error::from)?;
    let runs = base.join("runs");
    stage::sweep(&runs, Duration::from_secs(3600), |_| true);
    stage::sweep(
        &base.join("envs"),
        ctx.limits.install_timeout,
        envs::is_leftover,
    );
    let work = Work::create(&runs)?;
    fs::write(work.script(), &req.code).map_err(Error::from)?;
    let staged = stage::stage(&ctx.vault_root, &work.vault(), &req.files, &ctx.limits)?;
    // a run approved on the bytes of its files runs on exactly those bytes: a file that changed
    // between the approval and this staging stops the run before anything executes
    if let Some(approved) = &req.staged_digest {
        if stage::content_digest(&work.vault())? != *approved {
            return Err(Error::BadFile(
                "the files this run reads changed after they were approved; ask again".into(),
            ));
        }
    }
    // A run that names secrets is decided here, on what the app observed: after staging (so the
    // files' contents are in the digest) and before anything executes or installs. The values
    // exist from this point only, and only in this function's `values`.
    // A run that names none is decided there too when the caller asked (`Context::ask`): the same
    // card, no value.
    let values = if req.secrets.is_empty() && !ctx.ask {
        super::secrets::SecretPairs::default()
    } else {
        let approver = ctx.secrets.ok_or_else(|| {
            Error::Denied(super::secrets::Denied::Unavailable(
                "this run needs the Writer app to approve it, which only the app can do".into(),
            ))
        })?;
        let digest = super::secrets::call_digest(
            &req.code,
            &requirements,
            &req.secrets,
            &stage::content_digest(&work.vault())?,
            req.timeout.as_secs(),
        );
        approver
            .approve(&super::secrets::RunCall {
                names: &req.secrets,
                digest: &digest,
                code: &req.code,
                requirements: &requirements,
                files: &staged,
                timeout_secs: req.timeout.as_secs(),
            })
            .map_err(Error::Denied)?
    };

    // Built once: every text this run returns, a report or an error, goes through it.
    let scrub = super::secrets::Scrubber::new(&values.0);
    let launch = || -> Result<Report, Error> {
        let (python, mut roots, installed) = match &chosen {
            Toolchain::Uv(uv) => {
                let (dir, took) = ensure_env(ctx, uv, &requirements, &base, &work)?;
                let root = interpreter_root(ctx, &envs::python(&dir))?;
                (envs::python(&dir), vec![root, dir], took)
            }
            Toolchain::Python(py) => (py.clone(), vec![interpreter_root(ctx, py)?], None),
        };
        roots.dedup();

        let policy = Policy {
            reads: Reads::Only(roots),
            writes: vec![work.dir.clone()],
            network: ctx.settings.network,
            cwd: work.dir.clone(),
        };
        let args: Vec<OsString> = ["-I", "-B", "-u", "-X", "utf8"]
            .iter()
            .map(OsString::from)
            .chain([work.script().into()])
            .chain(req.args.iter().map(OsString::from))
            .collect();
        let wrapped = ctx
            .sandbox
            .wrap(&policy, &python, &args)
            .map_err(Error::NoSandbox)?;
        let mut env = narrow(&ctx.env);
        env.extend(home_vars(&work));
        env.push(pair("MPLBACKEND", "Agg"));
        env.push(pair("PYTHONUNBUFFERED", "1"));
        // the one place a secret enters a run: the script's own environment, after the install phase
        env.extend(values.0.iter().cloned());
        let bin = match &chosen {
            Toolchain::Uv(_) => format!("{}:", lossy(python.parent().unwrap_or(Path::new("/")))),
            Toolchain::Python(_) => String::new(),
        };
        env.push(pair("PATH", format!("{bin}/usr/bin:/bin")));
        // the system tool stubs (`xcrun`) look here instead of asking where the tools are
        if Path::new("/Library/Developer/CommandLineTools").is_dir() {
            env.push(pair("DEVELOPER_DIR", "/Library/Developer/CommandLineTools"));
        }

        let started = Instant::now();
        let done = exec(
            ctx.spawner,
            wrapped,
            &work.dir,
            env,
            req.timeout,
            ctx.limits.max_out,
            Some(&ctx.limits),
        )?;
        let duration = started.elapsed();
        log::info!(
        "python run: sandbox={} toolchain={} deps={} files={} secrets={} exit={:?} timed_out={} ms={}",
        ctx.sandbox.name(),
        match chosen {
            Toolchain::Uv(_) => "uv",
            Toolchain::Python(_) => "python",
        },
        requirements.len(),
        staged.len(),
        values.0.len(),
        done.output.code,
        done.timed_out,
        duration.as_millis()
    );
        let [out, err] = &done.raw;
        let (stdout, stderr) = if scrub.is_empty() {
            (done.output.stdout.clone(), done.output.stderr.clone())
        } else {
            (scrub.stream(out), scrub.stream(err))
        };
        Ok(Report {
            exit: done.output.code,
            timed_out: done.timed_out,
            timeout: req.timeout,
            duration,
            stdout,
            stderr,
            cut: done.cut,
            installed,
        })
    };
    launch().map_err(|e| e.scrubbed(&scrub))
}
