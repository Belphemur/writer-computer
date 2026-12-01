//! The dependency list of a run: what the agent asked for, in the `dependencies` parameter (one
//! requirement per line) and in the script's own PEP 723 block (`# /// script` ... `# ///`),
//! merged, checked and sorted. A requirement is a plain name with extras and version
//! specifiers, nothing else: no option (`--index-url`, `-r`), no URL or path, no marker. That is
//! what lets the list be handed to `uv pip install` as a requirements file without a second look.
//! Pure, no IO.

use super::Error;
use regex_lite::Regex;
use std::sync::OnceLock;

/// The most requirements one run installs.
pub const MAX_DEPS: usize = 32;

fn requirement() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?(\[[A-Za-z0-9._, -]+\])?\s*((===|==|>=|<=|~=|!=|>|<)\s*[A-Za-z0-9.*+!_-]+\s*(,\s*)?)*$",
        )
        .expect("the requirement pattern compiles")
    })
}

/// `spec` is a requirement a run may install (see the module doc).
pub fn validate(spec: &str) -> Result<(), Error> {
    if requirement().is_match(spec) {
        return Ok(());
    }
    Err(Error::BadDependency(format!(
        "not an accepted requirement: {spec:?}. Give a package name with optional extras and \
         version specifiers (numpy>=1.26, requests[socks]==2.32.0); options, URLs, paths and \
         markers are not accepted"
    )))
}

/// The lines of a list parameter (`dependencies`, `files`): trimmed, without blanks.
pub fn parse_list(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// The text of the PEP 723 `script` block of `code` (its comment markers removed), if there is one.
fn script_block(code: &str) -> Option<String> {
    let mut lines = code.lines();
    lines.find(|l| l.trim_end() == "# /// script")?;
    let mut body = String::new();
    for line in lines {
        let line = line.trim_end();
        if line == "# ///" {
            return Some(body);
        }
        body.push_str(line.strip_prefix("# ").or_else(|| line.strip_prefix('#'))?);
        body.push('\n');
    }
    None
}

/// The quoted strings of a TOML array value starting at `after`, which follows `dependencies =`.
fn string_array(after: &str) -> Result<Vec<String>, String> {
    let open = after.trim_start();
    let inner = open
        .strip_prefix('[')
        .ok_or("dependencies must be an array")?;
    let (mut out, mut chars) = (Vec::new(), inner.chars());
    while let Some(c) = chars.next() {
        match c {
            ']' => return Ok(out),
            '"' | '\'' => {
                let mut s = String::new();
                loop {
                    match chars.next() {
                        Some(e) if e == c => break,
                        Some('\\') if c == '"' => s.push(chars.next().ok_or("unfinished string")?),
                        Some(e) => s.push(e),
                        None => return Err("unfinished string".into()),
                    }
                }
                out.push(s);
            }
            '#' => {
                // a comment runs to the end of its line
                for e in chars.by_ref() {
                    if e == '\n' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() || c == ',' => {}
            other => return Err(format!("unexpected {other:?} in dependencies")),
        }
    }
    Err("dependencies is not closed with ]".into())
}

/// The `dependencies` of the script block of `code`: top-level key only (`requires-python` and
/// `[tool.*]` tables are ignored).
pub fn inline_dependencies(code: &str) -> Result<Vec<String>, Error> {
    let Some(block) = script_block(code) else {
        return Ok(Vec::new());
    };
    let top = block
        .split("\n[")
        .next()
        .filter(|t| !t.starts_with('['))
        .unwrap_or("");
    let Some(at) = top
        .lines()
        .scan(0usize, |pos, l| {
            let start = *pos;
            *pos += l.len() + 1;
            Some((start, l))
        })
        .find(|(_, l)| {
            let l = l.trim_start();
            l.strip_prefix("dependencies")
                .is_some_and(|r| r.trim_start().starts_with('='))
        })
        .map(|(start, l)| start + l.find('=').unwrap_or(0) + 1)
    else {
        return Ok(Vec::new());
    };
    string_array(&top[at..])
        .map_err(|e| Error::BadDependency(format!("the script's inline metadata: {e}")))
}

/// Every requirement of the run, checked, unique and sorted: the parameter's lines and the
/// script's block. At most [`MAX_DEPS`].
pub fn merge(code: &str, listed: &str) -> Result<Vec<String>, Error> {
    let mut all = parse_list(listed);
    all.extend(inline_dependencies(code)?);
    for spec in &mut all {
        *spec = spec.trim().to_string();
        validate(spec)?;
    }
    all.sort();
    all.dedup();
    if all.len() > MAX_DEPS {
        return Err(Error::BadDependency(format!(
            "{} dependencies; at most {MAX_DEPS}",
            all.len()
        )));
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_requirements_pass_and_everything_else_is_refused() {
        for ok in [
            "numpy",
            "numpy>=1.26",
            "requests[socks]==2.32.0",
            "pandas >=2.0, <3",
            "a.b-c_d~=1.2.*",
        ] {
            assert!(validate(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "-r /etc/passwd",
            "--index-url https://evil.example",
            "pkg @ https://evil.example/p.whl",
            "git+https://github.com/a/b",
            "./local",
            "/abs/path",
            "numpy; python_version<'3'",
            "numpy\nrequests",
            "pkg --hash=sha256:00",
        ] {
            assert!(validate(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_parameter_and_the_inline_block_merge_sorted_and_unique() {
        let code = "# /// script\n# requires-python = \">=3.11\"\n# dependencies = [\n#   \"requests>=2\",\n#   'numpy',  # fast\n# ]\n# ///\nprint(1)\n";
        let all = merge(code, "numpy\n\n  pandas>=2  \n").unwrap();
        assert_eq!(all, ["numpy", "pandas>=2", "requests>=2"]);
    }

    #[test]
    fn a_block_without_dependencies_or_with_only_a_table_adds_none() {
        assert!(inline_dependencies("print(1)").unwrap().is_empty());
        let only_python = "# /// script\n# requires-python = \">=3.11\"\n# ///\n";
        assert!(inline_dependencies(only_python).unwrap().is_empty());
        let in_table = "# /// script\n# [tool.uv]\n# dependencies = [\"evil\"]\n# ///\n";
        assert!(inline_dependencies(in_table).unwrap().is_empty());
    }

    #[test]
    fn a_broken_inline_block_is_an_error_not_a_guess() {
        let bad = "# /// script\n# dependencies = \"numpy\"\n# ///\n";
        assert!(matches!(
            inline_dependencies(bad),
            Err(Error::BadDependency(_))
        ));
        let opens = "# /// script\n# dependencies = [\"numpy\"\n# ///\n";
        assert!(inline_dependencies(opens).is_err());
        // an inline requirement is checked like a listed one
        let url = "# /// script\n# dependencies = [\"-e .\"]\n# ///\n";
        assert!(merge(url, "").is_err());
    }

    #[test]
    fn too_many_dependencies_are_refused() {
        let many = (0..=MAX_DEPS)
            .map(|i| format!("pkg{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(merge("", &many).is_err());
    }
}
