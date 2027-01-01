use super::*;
use parking_lot::Mutex;

/// A forge with one repository, `ada/notes`, that keeps its deploy keys.
pub(crate) struct FakeForge {
    pub keys: Mutex<Vec<Value>>,
    /// `METHOD path` and the login of each request.
    pub asked: Mutex<Vec<(String, Option<String>)>>,
    /// What it answers instead, by `METHOD path` (without the query).
    pub instead: Mutex<Vec<(String, u16, Value)>>,
    pub admin: Mutex<bool>,
}

impl Default for FakeForge {
    fn default() -> Self {
        FakeForge {
            keys: Mutex::default(),
            asked: Mutex::default(),
            instead: Mutex::default(),
            admin: Mutex::new(true),
        }
    }
}

impl FakeForge {
    pub fn answer(&self, what: &str, status: u16, body: Value) {
        self.instead.lock().push((what.into(), status, body));
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked
            .lock()
            .iter()
            .map(|(what, _)| what.clone())
            .collect()
    }
}

impl Http for FakeForge {
    fn send(&self, r: &Request<'_>) -> Result<Reply, String> {
        let url = url::Url::parse(&r.url).unwrap();
        assert_eq!(url.scheme(), "https");
        let what = format!("{} {}{}", r.method, url.host_str().unwrap(), url.path());
        self.asked
            .lock()
            .push((what.clone(), r.token.map(String::from)));
        if let Some((_, status, body)) = self.instead.lock().iter().find(|(w, _, _)| *w == what) {
            if *status == 0 {
                return Err("no answer in time".into());
            }
            return Ok(Reply {
                status: *status,
                body: body.clone(),
            });
        }
        let ok = |status, body| Ok(Reply { status, body });
        let mut keys = self.keys.lock();
        match (
            r.method,
            what.rsplit_once("/repos/ada/notes").map(|(_, rest)| rest),
        ) {
            ("GET", Some("")) => ok(
                200,
                json!({
                    "ssh_url": "ssh://git@forge.test:2222/ada/notes.git",
                    "clone_url": "https://forge.test/ada/notes.git",
                    "permissions": {"admin": *self.admin.lock()},
                }),
            ),
            // two on a page
            ("GET", Some("/keys")) => {
                let page: usize = url
                    .query_pairs()
                    .find(|(k, _)| k == "page")
                    .and_then(|(_, v)| v.parse().ok())
                    .unwrap_or(1);
                let some = keys.iter().skip((page - 1) * 2).take(2).cloned();
                ok(200, Value::Array(some.collect()))
            }
            ("POST", Some("/keys")) => {
                let mut key = r.body.clone().unwrap();
                if keys.iter().any(|k| k["key"] == key["key"]) {
                    let error = json!({"message": "key is already in use"});
                    let body = json!({"message": "Validation Failed", "errors": [error]});
                    return ok(422, body);
                }
                // Forgejo's rule, in its words; GitHub has none
                if keys.iter().any(|k| k["title"] == key["title"]) {
                    let line = "A key with the same name already exists";
                    return ok(422, json!({"message": line}));
                }
                key["id"] = json!(keys.len() + 100);
                keys.push(key.clone());
                ok(201, key)
            }
            ("DELETE", Some(rest)) => {
                let id: u64 = rest.trim_start_matches("/keys/").parse().unwrap();
                let before = keys.len();
                keys.retain(|k| k["id"] != id);
                ok(if keys.len() < before { 204 } else { 404 }, Value::Null)
            }
            _ => ok(404, json!({"message": "Not Found"})),
        }
    }
}

const PUBLIC: &str = "ssh-ed25519 AAAAC3Nz writer-server\n";
const KEYS: &str = "POST forge.test/api/v1/repos/ada/notes/keys";

fn at<'a>(token: &'a str) -> ForgeRepo<'a> {
    ForgeRepo {
        forge: &super::super::forgejo::FORGE,
        site: "Forgejo",
        host: "forge.test",
        owner: "ada",
        repo: "notes",
        token,
    }
}

#[test]
fn each_forge_has_its_own_address() {
    let api = |id: &str, host: &str| (super::super::forge::by_id(id).unwrap().api)(host);
    assert_eq!(api("gh", "github.com"), "https://api.github.com");
    assert_eq!(api("gh", "gist.github.com"), "https://api.github.com");
    assert_eq!(api("gh", "acme.ghe.com"), "https://api.acme.ghe.com");
    assert_eq!(api("gh", "git.acme.test"), "https://git.acme.test/api/v3");
    assert_eq!(api("fj", "codeberg.org"), "https://codeberg.org/api/v1");
}

#[test]
fn a_key_is_added_with_write_access_and_taken_away() {
    let forge = FakeForge::default();
    let at = at("tok");
    let facts = look(&forge, &at).unwrap();
    assert!(facts.admin);
    assert_eq!(
        facts.ssh_url.as_deref(),
        Some("ssh://git@forge.test:2222/ada/notes.git")
    );
    for n in 0..4 {
        let other = json!({"id": n, "key": format!("ssh-ed25519 AAAA{n}"), "read_only": false});
        forge.keys.lock().push(other);
    }
    let mine = title("Studio", PUBLIC);
    assert_eq!(add(&forge, &at, &mine, PUBLIC), Ok(Owner::Writer));
    {
        let keys = forge.keys.lock();
        let made = keys.last().unwrap();
        assert_eq!(made["title"], mine);
        assert_eq!(made["key"], PUBLIC.trim());
        assert_eq!(made["read_only"], false);
    }
    // again: it is there, on a later page
    assert_eq!(add(&forge, &at, &mine, PUBLIC), Ok(Owner::Writer));
    assert_eq!(forge.keys.lock().len(), 5);

    // the forge keeps it without its comment
    forge.keys.lock().last_mut().unwrap()["key"] = json!("ssh-ed25519 AAAAC3Nz");
    assert_eq!(remove(&forge, &at, &mine, PUBLIC), Ok(Owner::Writer));
    assert_eq!(forge.keys.lock().len(), 4);
    let gone = remove(&forge, &at, &mine, PUBLIC);
    assert_eq!(gone, Ok(Owner::Writer), "a key that is gone is done");
    assert_eq!(forge.keys.lock().len(), 4);
    let asked = forge.asked.lock();
    assert!(asked
        .iter()
        .all(|(_, token)| token.as_deref() == Some("tok")));
}

/// Writer takes away what it added, and nothing else.
#[test]
fn a_key_somebody_added_by_hand_stays_theirs() {
    let forge = FakeForge::default();
    let at = at("tok");
    let mine = title("Studio", PUBLIC);
    let by_hand = json!({"id": 1, "title": "server", "key": PUBLIC.trim(), "read_only": false});
    forge.keys.lock().push(by_hand);
    assert_eq!(add(&forge, &at, &mine, PUBLIC), Ok(Owner::User));
    assert_eq!(remove(&forge, &at, &mine, PUBLIC), Ok(Owner::User));
    assert_eq!(forge.keys.lock().len(), 1);
    // also one that cannot write: it is not taken away to make room
    forge.keys.lock()[0]["read_only"] = json!(true);
    let e = add(&forge, &at, &mine, PUBLIC).unwrap_err();
    assert_eq!(at.line(&e), "This key is on ada/notes without write access");
    assert_eq!(forge.keys.lock().len(), 1);
    let asked = forge.asked().join("\n");
    assert!(!asked.contains("DELETE"), "{asked}");
}

#[test]
fn a_title_is_of_one_key() {
    let other = "ssh-ed25519 AAAAC3N0 writer-server";
    let (a, b) = (title("Studio", PUBLIC), title("Studio", other));
    assert!(
        a.starts_with("Writer: Studio (") && a.ends_with(')') && a.len() == 25,
        "{a}"
    );
    assert_ne!(a, b);
    let forge = FakeForge::default();
    let at = at("tok");
    add(&forge, &at, &a, PUBLIC).unwrap();
    // Forgejo refuses a second key of a title, and that is not "used elsewhere"
    let e = add(&forge, &at, &a, other).unwrap_err();
    assert!(matches!(&e, KeyError::Other(why) if why.contains("same name")));
    assert_eq!(add(&forge, &at, &b, other), Ok(Owner::Writer));
}

#[test]
fn a_list_that_is_too_long_to_read_is_not_a_key_that_is_gone() {
    let forge = FakeForge::default();
    for n in 0..MAX_PAGES * 2 {
        forge
            .keys
            .lock()
            .push(json!({"id": n, "key": format!("ssh-ed25519 AAAA{n}")}));
    }
    let gone = remove(&forge, &at("tok"), "Writer: Studio", PUBLIC);
    assert_eq!(gone, Err(KeyError::Other(TOO_MANY.into())));
}

#[test]
fn each_refusal_has_its_line() {
    let said = |status: u16, body: Value| {
        let forge = FakeForge::default();
        forge.answer(KEYS, status, body);
        let at = at("tok");
        at.line(&add(&forge, &at, "Writer: Studio", PUBLIC).unwrap_err())
    };
    let admin = "Only an admin of ada/notes can add a deploy key";
    assert_eq!(said(403, json!({"message": "Forbidden"})), admin);
    assert_eq!(said(404, json!({"message": "Not Found"})), admin);
    assert_eq!(said(401, Value::Null), "Sign in again: fj auth login");
    assert_eq!(
        said(
            422,
            json!({"message": "Validation Failed", "errors": [{"message": "Deploy keys are disabled for this repository"}]})
        ),
        "This organization does not allow deploy keys. Use a token."
    );
    let used = "This key is used on another repository";
    let github =
        json!({"message": "Validation Failed", "errors": [{"message": "key is already in use"}]});
    assert_eq!(said(422, github), used);
    let forgejo = json!({"message": "Key content has been used as non-deploy key"});
    assert_eq!(said(422, forgejo), used);
    assert_eq!(
        said(500, json!({"message": "database is locked\nat x.go"})),
        "Forgejo did not add the key: database is locked"
    );
    assert_eq!(said(302, Value::Null), "Forgejo did not add the key");
    assert_eq!(
        said(0, Value::Null),
        "Forgejo did not add the key: no answer in time"
    );
}

#[tokio::test]
async fn a_login_goes_over_https_only() {
    let request = Request::get("http://forge.test/api/v1".into());
    let refused = send(&request).await.err().unwrap();
    assert_eq!(refused, "not an https address");
}
