//! Full-text search tests over synthetic vaults in temp dirs. No real data.

use super::fts::{fts_size_bytes, FtsMaintenance, FTS_MAX_BODY_BYTES};
use super::*;
use std::fs;
use std::time::Instant;
use tempfile::TempDir;

struct V {
    vault: TempDir,
    data: TempDir,
}

impl V {
    fn new() -> V {
        V {
            vault: TempDir::new().unwrap(),
            data: TempDir::new().unwrap(),
        }
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.vault.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    fn index(&self) -> Index {
        Index::open_for_cli(self.vault.path(), Some(self.data.path())).unwrap()
    }

    fn reindex(&self, index: &Index, rels: &[&str]) {
        index
            .index_paths_blocking(
                rels.iter()
                    .map(|r| self.vault.path().canonicalize().unwrap().join(r))
                    .collect(),
            )
            .unwrap();
    }
}

fn paths(page: &SearchPage) -> Vec<&str> {
    page.hits.iter().map(|h| h.path.as_str()).collect()
}

fn search(index: &Index, q: &str) -> SearchPage {
    index.search(q, &SearchOptions::default()).unwrap()
}

fn fixture() -> V {
    let v = V::new();
    v.write("Journal/Trip.md", "---\ntags: [travel]\nmood: happy\n---\n# Trip\nWe walked along the harbour.\nThe harbour lights were lovely.\n");
    v.write("Notes/Harbour.md", "# Harbour\nShort note.\n");
    v.write(
        "Notes/Misc.md",
        "A long note about many things. ".repeat(30).as_str(),
    );
    v.write(
        "Notes/Misc2.md",
        "Mentions harbour once in passing, among many other unrelated words that dilute it.\n",
    );
    v.write(
        "Projects/Alpha.md",
        "# Alpha plan\nBudget review and roadmap planning.\n#work\n",
    );
    v.write(
        "Projects/Beta.md",
        "Planning the budget; roadmap later. Excluded word: secret.\n",
    );
    v.write("café/résumé.md", "Résumé of a café owner.\n");
    v.write(
        "日本語/ノート.md",
        "私は東京に住んでいます。\n京都も好きです。\n",
    );
    v
}

#[test]
fn fts5_is_compiled_in_and_contentless_delete_works() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    let opts: Vec<String> = conn
        .prepare("PRAGMA compile_options")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        opts.iter().any(|o| o == "ENABLE_FTS5"),
        "bundled SQLite lacks FTS5: {opts:?}"
    );
    conn.execute_batch(
        "CREATE VIRTUAL TABLE t USING fts5(a, tokenize='unicode61 remove_diacritics 2', prefix='2 3', \
         content='', contentless_delete=1);
         INSERT INTO t(rowid, a) VALUES (1, 'Café au lait');
         DELETE FROM t WHERE rowid = 1;",
    )
    .unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM t WHERE t MATCH 'cafe'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(n, 0);
    let version: String = conn
        .query_row("SELECT sqlite_version()", [], |r| r.get(0))
        .unwrap();
    let minor: u32 = version.split('.').nth(1).unwrap().parse().unwrap();
    assert!(
        minor >= 43,
        "contentless_delete needs SQLite 3.43+, got {version}"
    );
}

#[test]
fn ranking_prefers_title_and_short_dense_notes() {
    let v = fixture();
    let index = v.index();
    let page = search(&index, "harbour");
    assert_eq!(page.total, 3);
    // Title match first, then the two-mention note, then the diluted one.
    assert_eq!(
        paths(&page),
        vec!["Notes/Harbour.md", "Journal/Trip.md", "Notes/Misc2.md"]
    );
    assert!(page.hits[0].score > page.hits[1].score && page.hits[1].score > page.hits[2].score);
    // Heading weight beats body weight.
    assert_eq!(paths(&search(&index, "plan")), vec!["Projects/Alpha.md"]); // heading word; no stemming
    let page = search(&index, "plan*");
    assert_eq!(paths(&page), vec!["Projects/Alpha.md", "Projects/Beta.md"]);
}

#[test]
fn phrases_prefix_exclusion_or_and_filters() {
    let v = fixture();
    let index = v.index();
    assert_eq!(
        paths(&search(&index, "\"budget review\"")),
        vec!["Projects/Alpha.md"]
    );
    assert!(search(&index, "\"review budget\"").hits.is_empty());
    assert_eq!(search(&index, "budget -review").total, 1);
    assert_eq!(
        paths(&search(&index, "budget -review")),
        vec!["Projects/Beta.md"]
    );
    assert_eq!(search(&index, "roadmap -\"budget review\"").total, 1);
    assert_eq!(search(&index, "secret OR lovely").total, 2);
    assert_eq!(
        paths(&search(&index, "budget tag:work")),
        vec!["Projects/Alpha.md"]
    );
    assert_eq!(
        paths(&search(&index, "budget path:Beta")),
        vec!["Projects/Beta.md"]
    );
    assert_eq!(
        paths(&search(&index, "file:trip harbour")),
        vec!["Journal/Trip.md"]
    );
    let o = SearchOptions {
        folder: Some("Projects".into()),
        ..Default::default()
    };
    assert_eq!(index.search("budget", &o).unwrap().total, 2);
    let o = SearchOptions {
        tags: vec!["#travel".into()],
        ..Default::default()
    };
    assert_eq!(
        paths(&index.search("harbour", &o).unwrap()),
        vec!["Journal/Trip.md"]
    );
    // Frontmatter values are searchable, keys are not.
    assert_eq!(paths(&search(&index, "happy")), vec!["Journal/Trip.md"]);
    assert!(search(&index, "mood").hits.is_empty());
    // Only-negative / punctuation-only queries match nothing and do not fail.
    assert_eq!(search(&index, "-secret").total, 0);
    assert_eq!(search(&index, "!!! ???").total, 0);
    let bad = SearchOptions {
        tags: vec!["###".into()],
        ..Default::default()
    };
    assert!(matches!(
        index.search("budget", &bad),
        Err(IndexError::Invalid(_))
    ));
}

#[test]
fn diacritics_fold_and_cjk_matches_substrings() {
    let v = fixture();
    let index = v.index();
    assert_eq!(paths(&search(&index, "resume")), vec!["café/résumé.md"]);
    assert_eq!(paths(&search(&index, "CAFE")), vec!["café/résumé.md"]);
    // CJK: each ideograph/kana is a token, so words inside a sentence match.
    let page = search(&index, "東京");
    assert_eq!(paths(&page), vec!["日本語/ノート.md"]);
    let s = &page.hits[0].snippets[0];
    assert_eq!(s.line, 1);
    assert_eq!(s.text, "私は東京に住んでいます。");
    let r = s.ranges[0];
    let u16s: Vec<u16> = s.text.encode_utf16().collect();
    assert_eq!(
        String::from_utf16_lossy(&u16s[r[0] as usize..r[1] as usize]),
        "東京"
    );
    assert_eq!(
        s.ranges.len(),
        1,
        "adjacent ideograph tokens merge into one range"
    );
    assert_eq!(search(&index, "京都").total, 1);
    assert_eq!(search(&index, "ノート").total, 1); // by file name too
    assert_eq!(search(&index, "東*").total, 1);
}

#[test]
fn snippets_have_disk_line_numbers_and_utf16_ranges() {
    let v = fixture();
    let index = v.index();
    let page = search(&index, "harbour");
    let trip = page
        .hits
        .iter()
        .find(|h| h.path == "Journal/Trip.md")
        .unwrap();
    // Frontmatter occupies lines 1-4; the matches are on disk lines 6 and 7.
    assert_eq!(
        trip.snippets.iter().map(|s| s.line).collect::<Vec<_>>(),
        vec![6, 7]
    );
    assert_eq!(trip.snippets[0].text, "We walked along the harbour.");
    assert_eq!(trip.snippets[0].ranges, vec![[20, 27]]);
    assert!(!trip.stale);
    // Long lines are windowed around the first match with ellipses.
    v.write(
        "Notes/Long.md",
        &format!("{} needle {}\n", "x ".repeat(200), "y ".repeat(200)),
    );
    let index = v.index();
    let o = SearchOptions {
        snippet_len: Some(40),
        ..Default::default()
    };
    let page = index.search("needle", &o).unwrap();
    let s = &page.hits[0].snippets[0];
    assert!(s.text.starts_with('…') && s.text.ends_with('…'));
    let u16s: Vec<u16> = s.text.encode_utf16().collect();
    let r = s.ranges[0];
    assert_eq!(
        String::from_utf16_lossy(&u16s[r[0] as usize..r[1] as usize]),
        "needle"
    );
    // Emoji before the match: ranges stay UTF-16 correct.
    v.write("Notes/Emoji.md", "😀😀 smile here\n");
    let index = v.index();
    let s = &search(&index, "smile").hits[0].snippets[0];
    assert_eq!(s.ranges, vec![[5, 10]]);
    // max_snippets = 0 reads no files.
    let o = SearchOptions {
        max_snippets: Some(0),
        ..Default::default()
    };
    assert!(index.search("smile", &o).unwrap().hits[0]
        .snippets
        .is_empty());
}

#[test]
fn stays_in_sync_on_edit_rename_and_delete() {
    let v = fixture();
    let index = v.index();
    assert_eq!(search(&index, "zebra").total, 0);
    v.write("Notes/Misc2.md", "now about zebra only\n");
    v.reindex(&index, &["Notes/Misc2.md"]);
    assert_eq!(paths(&search(&index, "zebra")), vec!["Notes/Misc2.md"]);
    assert!(!paths(&search(&index, "harbour")).contains(&"Notes/Misc2.md"));
    // Rename: the old path leaves the index, the new one enters it.
    fs::rename(
        v.vault.path().join("Notes/Misc2.md"),
        v.vault.path().join("Notes/Renamed.md"),
    )
    .unwrap();
    v.reindex(&index, &["Notes/Misc2.md", "Notes/Renamed.md"]);
    assert_eq!(paths(&search(&index, "zebra")), vec!["Notes/Renamed.md"]);
    assert_eq!(paths(&search(&index, "renamed")), vec!["Notes/Renamed.md"]);
    // Delete a note and a whole folder.
    fs::remove_file(v.vault.path().join("Notes/Renamed.md")).unwrap();
    v.reindex(&index, &["Notes/Renamed.md"]);
    assert_eq!(search(&index, "zebra").total, 0);
    fs::remove_dir_all(v.vault.path().join("Projects")).unwrap();
    v.reindex(&index, &["Projects"]);
    assert_eq!(search(&index, "roadmap").total, 0);
    // A new file may reuse a deleted row id: it must not inherit old text.
    v.write("New.md", "fresh content\n");
    v.reindex(&index, &["New.md"]);
    assert_eq!(search(&index, "roadmap").total, 0);
    assert_eq!(paths(&search(&index, "fresh")), vec!["New.md"]);
    // A warm refresh with deletions made behind the index's back.
    fs::remove_file(v.vault.path().join("New.md")).unwrap();
    index.refresh_blocking().unwrap();
    assert_eq!(search(&index, "fresh").total, 0);
    index
        .fts_maintenance(FtsMaintenance::IntegrityCheck)
        .unwrap();
}

/// On a host the agent is kept from the server's folders, and can swap an indexed note for a link into what only
/// Writer may read, before the watcher drops the row: the search reads nothing through it.
#[cfg(unix)]
#[test]
fn an_indexed_note_that_became_a_link_shows_nothing_of_its_target() {
    let v = fixture();
    let outside = TempDir::new().unwrap();
    v.write("Sub/Token.md", "the token of this note\n");
    let index = v.index();
    fs::write(outside.path().join("Token.md"), "token: host secret\n").unwrap();
    let at = |rel: &str| v.vault.path().join(rel);
    let hit = || {
        let page = index
            .search(
                "token",
                &SearchOptions {
                    max_snippets: Some(5),
                    ..Default::default()
                },
            )
            .unwrap();
        let hit = page.hits.iter().find(|h| h.path == "Sub/Token.md").unwrap();
        (hit.snippets.len(), hit.stale)
    };
    assert_eq!(hit(), (1, false));
    // the note itself, then the folder above it
    fs::remove_file(at("Sub/Token.md")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("Token.md"), at("Sub/Token.md")).unwrap();
    assert_eq!(hit(), (0, true));
    fs::remove_dir_all(at("Sub")).unwrap();
    std::os::unix::fs::symlink(outside.path(), at("Sub")).unwrap();
    assert_eq!(hit(), (0, true));
}

#[test]
fn stale_hits_are_flagged_not_trusted() {
    let v = fixture();
    let index = v.index();
    v.write(
        "Notes/Harbour.md",
        "# Harbour\nedited behind the index's back: harbour\n",
    );
    let page = search(&index, "harbour");
    let h = page
        .hits
        .iter()
        .find(|h| h.path == "Notes/Harbour.md")
        .unwrap();
    assert!(h.stale);
    // Line numbers still come from the current disk text.
    assert_eq!(
        h.snippets.iter().map(|s| s.line).collect::<Vec<_>>(),
        vec![1, 2]
    );
    fs::remove_file(v.vault.path().join("Notes/Harbour.md")).unwrap();
    let page = search(&index, "harbour");
    let h = page
        .hits
        .iter()
        .find(|h| h.path == "Notes/Harbour.md")
        .unwrap();
    assert!(h.stale && h.snippets.is_empty());
}

#[test]
fn case_sensitive_is_a_post_filter_on_text() {
    let v = fixture();
    v.write(
        "Notes/Case.md",
        "Rust and rust and RUST\nonly lower rust here\n",
    );
    let index = v.index();
    let o = |case| SearchOptions {
        case_sensitive: case,
        ..Default::default()
    };
    let loose = index.search("rust", &o(false)).unwrap();
    assert_eq!(loose.total, 1);
    let exact = index.search("Rust", &o(true)).unwrap();
    assert_eq!(exact.total, 1);
    let lines: Vec<_> = exact.hits[0].snippets.iter().map(|s| s.line).collect();
    assert_eq!(lines, vec![1]);
    assert_eq!(exact.hits[0].snippets[0].ranges.len(), 1);
    assert_eq!(index.search("rUsT", &o(true)).unwrap().total, 0);
    assert_eq!(index.search("Rus*", &o(true)).unwrap().total, 1);
    assert!(!exact.truncated);
}

#[test]
fn oversized_bodies_are_skipped_but_names_still_match() {
    let v = V::new();
    v.write(
        "Big.md",
        &format!(
            "# Big heading\n{}\nneedleinbody\n",
            "filler words here\n".repeat(FTS_MAX_BODY_BYTES / 18 + 10)
        ),
    );
    v.write("Small.md", "needleinbody\n");
    let index = v.index();
    assert_eq!(
        index.status().unwrap().last_scan.unwrap().fts_body_skipped,
        1
    );
    assert_eq!(paths(&search(&index, "needleinbody")), vec!["Small.md"]);
    assert_eq!(paths(&search(&index, "big")), vec!["Big.md"]);
    assert_eq!(paths(&search(&index, "heading")), vec!["Big.md"]);
    // No lines are produced for it either.
    let page = search(&index, "big");
    assert!(page.hits[0].snippets.is_empty());
}

#[test]
fn arbitrary_input_never_errors() {
    let v = fixture();
    let index = v.index();
    let alphabet: Vec<char> = "ab \"'*-:()^~NEAROTD.,;\\%_\0\u{1}\u{2}東京é😀\n\t{}[]#/"
        .chars()
        .collect();
    let mut seed = 0x9E3779B97F4A7C15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..1500 {
        let len = (next() % 40) as usize;
        let q: String = (0..len)
            .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
            .collect();
        for case in [false, true] {
            let o = SearchOptions {
                case_sensitive: case,
                ..Default::default()
            };
            // a structural mistake is an explicit `Invalid`; an SQL or FTS error never is
            if let Err(e) = index.search(&q, &o) {
                assert!(
                    matches!(e, IndexError::Invalid(_)),
                    "query {q:?} failed: {e}"
                );
            }
        }
    }
    for q in [
        "NEAR(a b)",
        "a AND OR NOT",
        "\"",
        "\"\"",
        "*",
        "a*b*",
        "-",
        "- -",
        "col:x",
        "title: harbour",
        "^harbour",
        "{harbour}",
        "harbour NOT lovely",
    ] {
        if let Err(e) = index.search(q, &SearchOptions::default()) {
            assert!(matches!(e, IndexError::Invalid(_)), "{q:?}: {e}");
        }
    }
}

#[test]
fn schema_bump_rebuilds_and_populates_fts() {
    let v = fixture();
    {
        let index = v.index();
        assert_eq!(search(&index, "harbour").total, 3);
        index.close();
    }
    // Downgrade the stored schema version, as an older build would have left it.
    let db = index_db_path(v.data.path(), &v.vault.path().canonicalize().unwrap());
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE meta SET value = '1' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
        conn.execute_batch("DROP TABLE notes_fts").unwrap();
    }
    let index = v.index();
    let st = index.status().unwrap();
    assert!(st.rebuilt_reason.unwrap().contains("schema version"));
    assert_eq!(search(&index, "harbour").total, 3);
}

#[test]
fn maintenance_commands_run() {
    let v = fixture();
    let index = v.index();
    index
        .fts_maintenance(FtsMaintenance::IntegrityCheck)
        .unwrap();
    index.fts_maintenance(FtsMaintenance::Optimize).unwrap();
    index
        .fts_maintenance(FtsMaintenance::IntegrityCheck)
        .unwrap();
    assert_eq!(search(&index, "harbour").total, 3);
    assert!(index.read(fts_size_bytes).unwrap() > 0);
}

/// Perf smoke: 3000 synthetic notes of about 3 KB. Prints cold-build time with
/// and without the full-text rows, the database size impact and query latency.
/// Asserts are generous; run with `--nocapture` to see the numbers.
#[test]
fn perf_smoke_cold_build_and_query_latency() {
    const N: usize = 3000;
    let words: Vec<String> = (0..2000)
        .map(|i| {
            format!(
                "w{:x}{}",
                i * 7919 % 4093,
                ["a", "ing", "tion", "er"][i % 4]
            )
        })
        .collect();
    let w = |i: usize| words[i].clone();
    let make = |dir: &std::path::Path| {
        let mut seed = 12345u64;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        for i in 0..N {
            let mut body = format!(
                "---\ntags: [t{}]\nstatus: s{}\n---\n# Note {i}\n",
                i % 17,
                i % 5
            );
            while body.len() < 3000 {
                for _ in 0..12 {
                    body.push_str(&words[next() % words.len()]);
                    body.push(' ');
                }
                body.push('\n');
            }
            body.push_str(&format!("uniquemarker{i}\n"));
            let p = dir.join(format!("d{}/n{i}.md", i % 30));
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        }
    };
    let measure = |fts: bool| {
        let v = V::new();
        make(v.vault.path());
        let index = Index::open(OpenParams {
            root: v.vault.path().to_path_buf(),
            app_data_dir: v.data.path().to_path_buf(),
            cancel: Arc::new(AtomicBool::new(false)),
            on_change: None,
        })
        .unwrap();
        index
            .shared
            .fts_disabled
            .store(!fts, std::sync::atomic::Ordering::Relaxed);
        let t = Instant::now();
        index.refresh_blocking().unwrap();
        let built = t.elapsed();
        // Fold the WAL into the main file so the size is comparable.
        index
            .read(|c| Ok(c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?))
            .ok();
        let size = fs::metadata(index.db_path()).unwrap().len();
        let fts_size = index.read(fts_size_bytes).unwrap();
        (v, index, built, size, fts_size)
    };
    let (_v0, _i0, base_t, base_size, _) = measure(false);
    let (_v1, index, fts_t, fts_total, fts_bytes) = measure(true);
    let index = Arc::new(index);
    let t = Instant::now();
    index.fts_maintenance(FtsMaintenance::Optimize).unwrap();
    let optimize_t = t.elapsed();
    let fts_bytes_optimized = index.read(fts_size_bytes).unwrap();
    let mut lat = Vec::new();
    let (w1, w2, w5) = (w(1), w(2), w(5));
    let queries = [
        w1.clone(),
        format!("{w1} {w2}"),
        format!("\"{w1} {w2}\""),
        "uniquemarker1234".to_string(),
        format!("{}*", &w1[..3]),
        format!("{w1} -{w2}"),
        format!("tag:t3 {w5}"),
        // boolean shapes: a filter branch beside a word, a filter minus a word, a group
        format!("tag:t3 OR {w5}"),
        format!("tag:t3 -{w5}"),
        format!("path:d1 -{w1} -{w2}"),
        format!("({w1} OR {w2}) -{w5}"),
    ];
    for q in &queries {
        let t = Instant::now();
        let page = index.search(q, &SearchOptions::default()).unwrap();
        lat.push((q.as_str(), t.elapsed(), page.total));
    }
    println!("perf: {N} notes ~3KB");
    println!(
        "perf: cold build without FTS rows {base_t:?}, with FTS {fts_t:?}, optimize {optimize_t:?}"
    );
    println!(
        "perf: db size without FTS {} KB, with FTS {} KB (fts tables {} KB, {} KB after optimize)",
        base_size / 1024,
        fts_total / 1024,
        fts_bytes / 1024,
        fts_bytes_optimized / 1024
    );
    for (q, d, n) in &lat {
        println!("perf: query {q:?}: {d:?} ({n} hits)");
    }
    assert!(fts_t.as_secs() < 60 && base_t.as_secs() < 60);
    assert!(lat.iter().all(|(_, d, _)| d.as_millis() < 1500), "{lat:?}");
    // a text query with a Bases filter over 3000 notes
    let t = Instant::now();
    let o = SearchOptions {
        bases_filter: Some("status == \"s1\"".into()),
        ..Default::default()
    };
    let page = search_filtered(&index, &w1, &o).unwrap();
    println!("perf: where: {:?} ({} hits)", t.elapsed(), page.total);
    assert!(t.elapsed().as_millis() < 3000);
    assert_eq!(
        index
            .search("uniquemarker1234", &SearchOptions::default())
            .unwrap()
            .total,
        1
    );
}

/// Links, backlinks and the search "title" come from the file name: a note's
/// frontmatter `title` and first heading are text to search, never a name.
#[test]
fn file_name_not_title_drives_links_and_the_title_column() {
    let v = V::new();
    v.write(
        "notes/plain-name.md",
        "---\ntitle: Fancy Display Title\n---\n# Quasar Heading\nbody\n",
    );
    v.write("other/Fancy Display Title.md", "# Something Else\n");
    v.write(
        "src.md",
        "[[plain-name]] [[Fancy Display Title]] [[Quasar Heading]] [[PLAIN-NAME#Quasar Heading|x]]\n",
    );
    let index = v.index();
    let link = |raw: &str| {
        index
            .links("src.md")
            .unwrap()
            .into_iter()
            .find(|l| l.raw == raw)
            .unwrap()
            .target
    };
    assert_eq!(link("plain-name").as_deref(), Some("notes/plain-name.md"));
    // `title:` of plain-name.md is ignored: the name goes to the file called that
    assert_eq!(
        link("Fancy Display Title").as_deref(),
        Some("other/Fancy Display Title.md")
    );
    assert_eq!(link("Quasar Heading"), None);
    assert_eq!(link("PLAIN-NAME").as_deref(), Some("notes/plain-name.md"));
    assert_eq!(index.backlinks("notes/plain-name.md").unwrap().len(), 2);
    assert!(index
        .unresolved()
        .unwrap()
        .iter()
        .any(|u| u.target == "Quasar Heading"));
    // the hit's title is the file stem, whatever the frontmatter or heading says
    let page = search(&index, "plain-name");
    assert_eq!(page.hits[0].path, "notes/plain-name.md");
    assert_eq!(page.hits[0].title, "plain-name");
    // frontmatter title and H1 stay searchable as text
    assert!(paths(&search(&index, "Quasar")).contains(&"notes/plain-name.md"));
    assert!(paths(&search(&index, "Fancy")).contains(&"notes/plain-name.md"));
}

#[test]
fn file_name_match_outranks_heading_and_body_matches() {
    let v = V::new();
    v.write("a/Comet.md", "nothing relevant\n");
    v.write("b/other.md", "# Comet\nComet comet comet comet\n");
    // a property value (not the `title` override, which ranks like a name) stays a weak match
    v.write("c/third.md", "---\nstatus: Comet\n---\nComet\n");
    let index = v.index();
    assert_eq!(search(&index, "comet").hits[0].path, "a/Comet.md");
}

const NOW_MS: i64 = 1_800_000_000_000;
const DAY_MS: i64 = 86_400_000;

fn ranked(index: &Index, q: &str, opened: &[(&str, i64)]) -> SearchPage {
    let mut opts = SearchOptions {
        recency: true,
        fuzzy: true,
        now_ms: NOW_MS,
        ..Default::default()
    };
    opts.opened = opened.iter().map(|(p, t)| (p.to_string(), *t)).collect();
    index.search(q, &opts).unwrap()
}

fn set_mtime(v: &V, rel: &str, ms: i64) {
    let f = fs::OpenOptions::new()
        .write(true)
        .open(v.vault.path().join(rel))
        .unwrap();
    f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms as u64))
        .unwrap();
}

#[test]
fn recency_breaks_ties_between_equally_relevant_notes() {
    let v = V::new();
    // Identical text: bm25 ties, so only recency can order them.
    for n in ["a", "b", "c"] {
        v.write(
            &format!("{n}.md"),
            "# Quarterly review\nThe quarterly numbers.\n",
        );
        set_mtime(&v, &format!("{n}.md"), NOW_MS - 400 * DAY_MS);
    }
    set_mtime(&v, "b.md", NOW_MS - DAY_MS);
    let index = v.index();
    // No recency: path order.
    assert_eq!(
        paths(&search(&index, "quarterly")),
        ["a.md", "b.md", "c.md"]
    );
    // Modified recently wins.
    assert_eq!(
        paths(&ranked(&index, "quarterly", &[])),
        ["b.md", "a.md", "c.md"]
    );
    // Opened just now beats modified yesterday.
    let page = ranked(&index, "quarterly", &[("c.md", NOW_MS - 1000)]);
    assert_eq!(paths(&page)[0], "c.md");
    assert_eq!(page.total, 3);
}

/// `YYYY-MM-DDTHH:mm:ssZ` of epoch milliseconds, for a stored `updated_at`.
fn stored_utc(ms: i64) -> String {
    format!("{}Z", crate::bases::datetime::iso_string(ms, true))
}

#[test]
fn recency_reads_the_file_time_while_writer_does_not_keep_updated_at() {
    // nothing stamps an edit yet (`note_stamp::STAMPING_LIVE`): a stale property must not sink a
    // note just saved, so ranking reads the file times
    let v = V::new();
    let note = |updated: &str| {
        format!("---\nupdated_at: {updated}\n---\n# Quarterly review\nThe quarterly numbers.\n")
    };
    // the file times say the opposite of the notes: a was just written, but its note says it was
    // last updated a year ago; b is a fresh clone of a note updated yesterday
    v.write("a.md", &note(&stored_utc(NOW_MS - 400 * DAY_MS)));
    v.write("b.md", &note(&stored_utc(NOW_MS - DAY_MS)));
    set_mtime(&v, "a.md", NOW_MS - DAY_MS);
    set_mtime(&v, "b.md", NOW_MS - 400 * DAY_MS);
    let index = v.index();
    assert_eq!(paths(&ranked(&index, "quarterly", &[])), ["a.md", "b.md"]);
}

#[test]
fn recency_does_not_beat_a_much_better_text_match() {
    let v = V::new();
    v.write("Dense.md", "# Harbour\nHarbour harbour harbour.\n");
    v.write(
        "Weak.md",
        &format!("{} harbour once.\n", "filler words ".repeat(200)),
    );
    set_mtime(&v, "Dense.md", NOW_MS - 400 * DAY_MS);
    set_mtime(&v, "Weak.md", NOW_MS);
    let index = v.index();
    let page = ranked(&index, "harbour", &[("Weak.md", NOW_MS)]);
    assert_eq!(paths(&page)[0], "Dense.md");
}

#[test]
fn fuzzy_fallback_finds_typos_in_names_headings_and_tags() {
    let v = fixture();
    v.write("People/François Lamarre.md", "Met at the conference.\n");
    v.write("Ideas/x.md", "# Sailing regatta plans\nText.\n#boating\n");
    let index = v.index();
    // Exact search finds nothing for the misspelling...
    assert!(search(&index, "francios lamare").hits.is_empty());
    // ...the fuzzy fallback finds the person, flagged as fuzzy.
    let page = ranked(&index, "francios lamare", &[]);
    assert_eq!(paths(&page), ["People/François Lamarre.md"]);
    assert!(page.hits[0].fuzzy && page.hits[0].snippets.is_empty());
    assert_eq!(page.total, 1);
    // Heading typo.
    assert_eq!(paths(&ranked(&index, "regata", &[])), ["Ideas/x.md"]);
    // Plenty of exact matches: no fuzzy extras.
    let page = ranked(&index, "harbour", &[]);
    assert!(page.hits.iter().all(|h| !h.fuzzy));
    // Off by default.
    assert!(index
        .search(
            "francios lamare",
            &SearchOptions {
                recency: true,
                ..Default::default()
            }
        )
        .unwrap()
        .hits
        .is_empty());
}

/// Fuzzy fallback and recency re-rank latency on 10k synthetic notes. Run with
/// `cargo test --release perf_fuzzy_10k -- --ignored --nocapture`.
#[test]
#[ignore]
fn perf_fuzzy_10k() {
    let v = V::new();
    for i in 0..10_000 {
        v.write(
            &format!(
                "area-{}/Note {} {}.md",
                i % 20,
                i,
                ["alpha", "budget", "retro", "Francois Lamarre"][i % 4]
            ),
            &format!(
                "# Heading {i} planning\nbody text {i} harbour\n#tag{}\n",
                i % 50
            ),
        );
    }
    let index = v.index();
    for (q, label) in [
        ("francios lamare", "fuzzy fallback"),
        ("harbour", "recency re-rank"),
        ("planing", "heading typo"),
    ] {
        let t = Instant::now();
        let page = ranked(&index, q, &[]);
        println!(
            "PERF {label} {q:?}: {:?} ({} hits)",
            t.elapsed(),
            page.total
        );
    }
}

#[test]
fn title_override_is_searchable_ranked_like_a_name_and_reported() {
    let v = V::new();
    v.write(
        "notes/plain-name.md",
        "---\ntitle: Zephyrine Quartz\n---\n# Heading Only\nbody text\n",
    );
    v.write("other/mention.md", "zephyrine appears once in the body\n");
    v.write("other/plain.md", "no override here\n");
    let index = v.index();
    // the override word appears nowhere else in that note, yet it is found
    let page = search(&index, "Zephyrine");
    assert_eq!(page.hits[0].path, "notes/plain-name.md");
    assert_eq!(page.hits[0].title, "plain-name");
    assert_eq!(
        page.hits[0].title_override.as_deref(),
        Some("Zephyrine Quartz")
    );
    // it outranks a body-only mention
    assert_eq!(paths(&page), ["notes/plain-name.md", "other/mention.md"]);
    // a note without an override carries none, and headings are never an override
    let page = search(&index, "plain");
    let plain = page
        .hits
        .iter()
        .find(|h| h.path == "other/plain.md")
        .unwrap();
    assert_eq!(plain.title_override, None);
    let page = search(&index, "Heading");
    assert_eq!(
        page.hits[0].title_override.as_deref(),
        Some("Zephyrine Quartz")
    ); // same note, via its H1
    assert_eq!(page.hits[0].path, "notes/plain-name.md");
}

#[test]
fn fuzzy_fallback_matches_the_title_override_too() {
    let v = V::new();
    v.write("a/x.md", "---\ntitle: Quarterly Planning\n---\nnothing\n");
    let index = v.index();
    let mut opts = SearchOptions {
        fuzzy: true,
        ..Default::default()
    };
    opts.recency = false;
    let page = index.search("Quarterley Planing", &opts).unwrap();
    assert!(page.hits.iter().any(|h| h.path == "a/x.md" && h.fuzzy));
    let hit = page.hits.iter().find(|h| h.path == "a/x.md").unwrap();
    assert_eq!(hit.title_override.as_deref(), Some("Quarterly Planning"));
}

#[test]
fn fuzzy_fallback_lists_base_files_by_stem_and_by_full_name() {
    let v = V::new();
    v.write("Bases/tasks.base", "views: []\n");
    v.write("notes/other.md", "nothing\n");
    let index = v.index();
    for q in ["tasks", "tasks.base", "taks.base"] {
        let page = ranked(&index, q, &[]);
        assert_eq!(paths(&page), ["Bases/tasks.base"], "query {q}");
        assert!(page.hits[0].fuzzy && page.hits[0].snippets.is_empty());
    }
}

#[test]
fn base_files_are_listed_by_name_even_when_many_notes_match_the_text() {
    // A `.base` has no full-text row, so it can only surface through its name. A query that
    // many notes mention (>= FUZZY_FEW) must still list it, ahead of the body matches.
    let v = V::new();
    v.write("Bases/Projects/tasks.base", "views: []\n");
    for i in 0..8 {
        v.write(
            &format!("notes/n{i}.md"),
            "open tasks and the base plan for the week\n",
        );
    }
    let index = v.index();
    for q in ["tasks", "tasks.base"] {
        let page = ranked(&index, q, &[]);
        let base = page
            .hits
            .iter()
            .position(|h| h.path == "Bases/Projects/tasks.base")
            .unwrap_or_else(|| panic!("query {q}: base missing from {:?}", paths(&page)));
        assert_eq!(base, 0, "query {q}: a name match leads the body matches");
        assert!(page.hits[base].fuzzy && page.hits[base].snippets.is_empty());
        if q == "tasks" {
            assert!(page.hits.len() > 8, "the body matches still follow");
        }
    }
    // not for a query the name does not match, and not when fuzzy is off
    assert!(!paths(&ranked(&index, "plan", &[])).contains(&"Bases/Projects/tasks.base"));
    let plain = index.search("tasks", &SearchOptions::default()).unwrap();
    assert!(!paths(&plain).contains(&"Bases/Projects/tasks.base"));
}

fn scored_hit(score: f64, fuzzy: bool) -> SearchHit {
    SearchHit {
        path: "a.md".into(),
        title: "a".into(),
        title_override: None,
        folder: String::new(),
        kind: "note".into(),
        score,
        fuzzy,
        snippets: Vec::new(),
        stale: false,
    }
}

#[test]
fn relevance_is_relative_to_the_best_text_hit() {
    let hits = [
        scored_hit(8.0, false),
        scored_hit(6.0, false),
        scored_hit(1.0, false),
    ];
    let r = relevance(&hits, true);
    assert_eq!(
        r.iter().map(|r| r.score).collect::<Vec<_>>(),
        [Some(1.0), Some(0.75), Some(0.13)]
    );
    assert!(r.iter().all(|r| r.kind == MatchKind::Text));
}

#[test]
fn relevance_best_is_the_max_whatever_the_order_and_rounds_to_two_decimals() {
    let r = relevance(&[scored_hit(1.0, false), scored_hit(3.0, false)], true);
    assert_eq!(r[0].score, Some(0.33));
    assert_eq!(r[1].score, Some(1.0));
}

#[test]
fn relevance_fuzzy_hits_are_marked_and_carry_no_score() {
    let r = relevance(&[scored_hit(10.0, false), scored_hit(0.2, true)], true);
    assert_eq!((r[0].kind, r[0].score), (MatchKind::Text, Some(1.0)));
    assert_eq!((r[1].kind, r[1].score), (MatchKind::Fuzzy, None));
    let r = relevance(&[scored_hit(0.2, true)], true);
    assert_eq!((r[0].kind, r[0].score), (MatchKind::Fuzzy, None));
}

#[test]
fn relevance_edge_cases() {
    assert!(relevance(&[], true).is_empty());
    let r = relevance(&[scored_hit(0.0, false), scored_hit(0.0, false)], true);
    assert!(r.iter().all(|r| r.score == Some(0.0)));
    // a query of filters alone is listed, not ranked
    let r = relevance(&[scored_hit(0.0, false)], false);
    assert_eq!((r[0].kind, r[0].score), (MatchKind::Filter, None));
}

#[test]
fn archived_files_are_left_out_of_search_and_listings_but_stay_in_the_index() {
    const ARCHIVE: &str = "Archive/Projects";
    let v = V::new();
    v.write("Live.md", "live quokka note, links [[Shelved]]\n");
    v.write(
        "Archive/Projects/Demo/Shelved.md",
        "shelved quokka [[Live]]\n",
    );
    v.write("Archive/Projects 2/Near.md", "lookalike quokka\n");
    let index = v.index();
    index.refresh_blocking().unwrap();
    let hidden = SearchOptions {
        exclude_folder: Some(ARCHIVE.into()),
        ..SearchOptions::default()
    };
    let shelved = "Archive/Projects/Demo/Shelved.md";

    // full text, a filter-only query and the fuzzy fallback (a typo only matches by fuzzy)
    let fuzzy = SearchOptions {
        fuzzy: true,
        ..SearchOptions::default()
    };
    for q in ["quokka", "path:Demo", "kind:note", "Shelvd"] {
        let all = index.search(q, &fuzzy).unwrap();
        assert!(paths(&all).contains(&shelved), "{q}: {:?}", paths(&all));
        let kept = index
            .search(
                q,
                &SearchOptions {
                    fuzzy: true,
                    ..hidden.clone()
                },
            )
            .unwrap();
        assert!(!paths(&kept).contains(&shelved), "{q}: {:?}", paths(&kept));
    }
    assert!(paths(&search(&index, "quokka")).contains(&shelved));
    let kept = index.search("quokka", &hidden).unwrap();
    assert_eq!(kept.total, 2);
    assert!(paths(&kept).contains(&"Archive/Projects 2/Near.md"));

    // the listing
    let listed = |exclude_folder: Option<&str>| {
        index
            .query_files(&FileFilter {
                exclude_folder: exclude_folder.map(str::to_string),
                ..FileFilter::default()
            })
            .unwrap()
    };
    assert_eq!(listed(None).total, 3);
    assert_eq!(listed(Some(ARCHIVE)).total, 2);

    // still indexed: links resolve to it, backlinks come from and reach it
    assert_eq!(
        index.resolve_link("Live.md", "Shelved").unwrap().as_deref(),
        Some(shelved)
    );
    assert!(index
        .backlinks("Live.md")
        .unwrap()
        .iter()
        .any(|b| b.source == shelved));
    assert!(index
        .backlinks(shelved)
        .unwrap()
        .iter()
        .any(|b| b.source == "Live.md"));

    // a search scoped to the archive itself finds what is there (the chat search of an archived
    // project): the caller lifts the filter with `archive::scoped`
    let scoped = |scope: &str| SearchOptions {
        folder: Some(scope.into()),
        exclude_folder: crate::archive::scoped(Some(ARCHIVE.into()), Some(scope)),
        ..SearchOptions::default()
    };
    assert!(paths(
        &index
            .search("quokka", &scoped("Archive/Projects/Demo"))
            .unwrap()
    )
    .contains(&shelved));
    assert!(index
        .search("quokka", &scoped("Archive"))
        .unwrap()
        .hits
        .iter()
        .all(|h| h.path != shelved));

    // moving the folder in or out of the archive is the next call's argument: no reindex
    let other = SearchOptions {
        exclude_folder: Some("Archive/Projects 2".into()),
        ..SearchOptions::default()
    };
    let moved = index.search("quokka", &other).unwrap();
    assert!(
        paths(&moved).contains(&shelved) && !paths(&moved).contains(&"Archive/Projects 2/Near.md")
    );
}

// ---------------------------------------------------------------------------
// The boolean language (SPECs/search-spec.md "Query language")
// ---------------------------------------------------------------------------

/// A small budget vault: an agent query that mixes a tag and phrases is searched in `Projects/Budget`.
fn budget_vault() -> V {
    let v = V::new();
    let dir = "Projects/Budget";
    v.write(
        &format!("{dir}/Bill.md"),
        "---\ntags: [budget]\n---\nMonthly bill review.\n",
    );
    v.write(
        &format!("{dir}/Egress.md"),
        "There is a hidden cost in egress traffic.\n",
    );
    v.write(
        &format!("{dir}/Idle.md"),
        "Idle instances are pure waste, waste, waste.\n",
    );
    v.write(&format!("{dir}/Plain.md"), "Nothing relevant lives here.\n");
    v.write("Other/Elsewhere.md", "waste elsewhere\n");
    v.write(
        "Archive2/Old.md",
        "---\ntags: [budget]\n---\nwaste in an old note\n",
    );
    v
}

fn sorted(page: &SearchPage) -> Vec<&str> {
    let mut p = paths(page);
    p.sort_unstable();
    p
}

#[test]
fn a_filter_inside_an_or_is_an_alternative_not_a_condition_on_the_whole_query() {
    let v = budget_vault();
    let index = v.index();
    let scope = SearchOptions {
        folder: Some("Projects/Budget".into()),
        ..Default::default()
    };
    let q = "tag:budget OR \"hidden cost\" OR \"waste\" OR \"stale\" OR \"idle\"";
    let dir = "Projects/Budget";
    let page = index.search(q, &scope).unwrap();
    assert_eq!(
        sorted(&page),
        vec![
            format!("{dir}/Bill.md"),
            format!("{dir}/Egress.md"),
            format!("{dir}/Idle.md")
        ]
    );
    // text matches first (Idle has the most "waste"), then the file found only by its tag,
    // with no snippet and score 0
    let last = page.hits.last().unwrap();
    assert!(last.path.ends_with("Bill.md") && last.score == 0.0 && last.snippets.is_empty());
    assert!(page.hits[..2]
        .iter()
        .all(|h| h.score > 0.0 && !h.snippets.is_empty()));
    // the old reading (the filter ANDed with the rest) found nothing here
    assert_eq!(
        search(&index, "tag:budget waste").total,
        1 // Archive2/Old.md carries the tag and the word
    );
}

#[test]
fn operators_precedence_groups_and_not() {
    let v = fixture();
    let index = v.index();
    let n = |q: &str| sorted(&search(&index, q)).len();
    // NOT > AND > OR
    assert_eq!(n("secret OR lovely"), 2);
    assert_eq!(n("budget AND roadmap"), 2);
    assert_eq!(n("budget roadmap"), 2);
    assert_eq!(
        paths(&search(&index, "secret OR lovely budget")),
        vec!["Projects/Beta.md"]
    );
    assert_eq!(
        sorted(&search(&index, "(secret OR lovely) harbour")),
        vec!["Journal/Trip.md"]
    );
    assert_eq!(n("budget NOT review"), 1);
    assert_eq!(n("budget -review"), 1);
    assert_eq!(n("NOT review budget"), 1);
    assert_eq!(n("budget AND NOT (review OR secret)"), 0);
    assert_eq!(n("budget (review OR secret)"), 2);
    assert_eq!(n("((budget))"), 2);
    // `a OR b -c` is a OR (b AND NOT c)
    assert_eq!(paths(&search(&index, "secret OR review -budget")).len(), 1);
    // lowercase operators are words; quoted or dashed ones are data
    assert_eq!(n("harbour and lovely"), 0);
    assert_eq!(n("\"budget\" \"OR\" roadmap"), 0);
    // exclusion alone matches nothing, with or without a group
    assert_eq!(n("-secret"), 0);
    assert_eq!(n("NOT (secret OR lovely)"), 0);
    // a negated group beside a positive branch is the rest of the vault
    assert!(n("secret OR NOT harbour") > 3);
}

#[test]
fn filters_are_terms_inside_groups_and_not() {
    let v = budget_vault();
    let index = v.index();
    let p = |q: &str| -> Vec<String> {
        sorted(&search(&index, q))
            .into_iter()
            .map(String::from)
            .collect()
    };
    assert_eq!(
        p("waste NOT path:Archive2"),
        vec![
            "Other/Elsewhere.md".to_string(),
            "Projects/Budget/Idle.md".to_string()
        ]
    );
    assert_eq!(p("waste -path:Archive2 -path:Other").len(), 1);
    assert_eq!(p("(tag:budget OR file:Egress) -path:Archive2").len(), 2);
    assert_eq!(p("(tag:budget OR path:Other) waste").len(), 2);
    // the flat way: filters AND the text; repeated kind: are alternatives
    assert_eq!(p("waste tag:budget").len(), 1);
    assert_eq!(p("waste kind:note kind:pdf").len(), 3);
    assert_eq!(p("waste kind:pdf").len(), 0);
    // a filter-only query with groups lists files, no snippets
    let page = search(&index, "(tag:budget OR path:Other) -path:Archive2");
    assert_eq!(page.total, 2);
    assert!(page
        .hits
        .iter()
        .all(|h| h.snippets.is_empty() && h.score == 0.0));
    // only exclusions of filters match nothing
    assert_eq!(search(&index, "NOT path:Archive2").total, 0);
}

#[test]
fn a_file_matched_by_several_branches_scores_their_sum_and_unscored_files_come_last_newest_first() {
    let v = budget_vault();
    let index = v.index();
    let dir = "Projects/Budget";
    // Idle matches both text branches; Egress one; Bill is found by tag only
    set_mtime(&v, &format!("{dir}/Bill.md"), 1_000);
    index
        .index_paths_blocking(vec![v
            .vault
            .path()
            .canonicalize()
            .unwrap()
            .join(format!("{dir}/Bill.md"))])
        .unwrap();
    let page = search(&index, "tag:budget OR waste OR idle");
    let by = |s: &str| page.hits.iter().find(|h| h.path.ends_with(s)).unwrap();
    assert!(
        by("Idle.md").score > by("Elsewhere.md").score,
        "two branches beat one"
    );
    let unscored: Vec<&str> = page
        .hits
        .iter()
        .filter(|h| h.score == 0.0)
        .map(|h| h.path.as_str())
        .collect();
    assert!(unscored
        .iter()
        .all(|p| p.ends_with("Bill.md") || p.ends_with("Old.md")));
    let first_unscored = page.hits.iter().position(|h| h.score == 0.0).unwrap();
    assert!(page.hits[first_unscored..].iter().all(|h| h.score == 0.0));
}

#[test]
fn the_fuzzy_fallback_keeps_the_filters_of_the_query() {
    let v = fixture();
    v.write("People/François Lamarre.md", "Met at the conference.\n");
    let index = v.index();
    let o = SearchOptions {
        fuzzy: true,
        ..Default::default()
    };
    let hit = |q: &str| {
        index
            .search(q, &o)
            .unwrap()
            .hits
            .iter()
            .any(|h| h.path.ends_with("François Lamarre.md") && h.fuzzy)
    };
    assert!(hit("francios lamare"));
    assert!(hit("francios lamare path:People"));
    assert!(hit("francios lamare (path:People OR tag:zzz)"));
    assert!(!hit("francios lamare path:Journal"));
    assert!(!hit("francios lamare -path:People"));
}

#[test]
fn the_palette_never_errors_on_a_query_in_the_middle_of_being_typed() {
    let v = budget_vault();
    let index = v.index();
    let o = SearchOptions {
        as_you_type: true,
        ..Default::default()
    };
    let full = "(waste OR \"hidden cost\") AND NOT path:Archive2 -tag:x OR (idle";
    for end in 0..=full.len() {
        if full.is_char_boundary(end) {
            index
                .search(&full[..end], &o)
                .unwrap_or_else(|e| panic!("{:?}: {e}", &full[..end]));
        }
    }
    assert_eq!(
        index.search("(waste OR ide", &o).unwrap().total,
        4 // waste: Idle, Elsewhere, Old; ide* finds Idle again, already counted
            - 1
    );
}

#[test]
fn structural_mistakes_are_explicit_errors_for_the_cli_and_the_agent() {
    let v = budget_vault();
    let index = v.index();
    for q in [
        "(waste OR idle",
        "waste OR",
        "NOT",
        "waste ()",
        "OR waste",
        "kind:nope waste",
    ] {
        assert!(
            matches!(search_err(&index, q), IndexError::Invalid(_)),
            "{q}"
        );
    }
}

fn search_err(index: &Index, q: &str) -> IndexError {
    index.search(q, &SearchOptions::default()).unwrap_err()
}

#[test]
fn operator_heavy_random_input_never_makes_an_sql_or_fts_error() {
    let v = budget_vault();
    let index = v.index();
    let atoms = [
        "(",
        ")",
        "OR",
        "AND",
        "NOT",
        "-",
        "waste",
        "\"hidden cost\"",
        "idle*",
        "tag:budget",
        "-path:Archive2",
        "kind:note",
        "ext:md",
        "file:Bill",
        "((",
        "))",
        "\"",
        "*",
        "!!!",
        "-(",
        "NEAR(a",
        "a)",
    ];
    let mut seed = 0xD1B54A32D192ED03u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..1500 {
        let n = (next() % 9) as usize;
        let q = (0..n)
            .map(|_| atoms[(next() % atoms.len() as u64) as usize])
            .collect::<Vec<_>>()
            .join(if next() % 4 == 0 { "" } else { " " });
        for (case, as_you_type) in [(false, false), (true, false), (false, true)] {
            // the options a surface adds: recency, a folder scope, the kind chips
            for extra in 0..3 {
                let o = SearchOptions {
                    case_sensitive: case,
                    as_you_type,
                    fuzzy: !case,
                    recency: extra == 1,
                    folder: (extra == 2).then(|| "Projects".to_string()),
                    kinds: if extra == 2 {
                        vec!["note".to_string()]
                    } else {
                        vec![]
                    },
                    ..Default::default()
                };
                match index.search(&q, &o) {
                    Ok(_) => {}
                    Err(IndexError::Invalid(_)) if !as_you_type => {}
                    Err(e) => panic!("query {q:?} (as_you_type {as_you_type}) failed: {e}"),
                }
            }
        }
    }
}

#[test]
fn flat_queries_keep_one_leaf_and_the_old_ranking() {
    use super::search_plan::Plan;
    use super::search_query::parse_query;
    // `a b -c tag:x` is one MATCH and a condition: the old shape, driven by the FTS table
    let plan = Plan::compile(&parse_query("a b -c tag:x", false).unwrap()).unwrap();
    let s = plan.scored();
    assert!(
        s.from.starts_with("notes_fts CROSS JOIN files f"),
        "{}",
        s.from
    );
    assert!(!s.has_unscored);
    assert_eq!(s.binds.len(), 2, "one MATCH and one tag");
    // a filter branch of an OR has no driver
    let plan = Plan::compile(&parse_query("a OR tag:x", false).unwrap()).unwrap();
    assert!(plan.scored().has_unscored);
}

// ---------------------------------------------------------------------------
// `where`: a Bases filter ANDed with the query (index/search_where.rs)
// ---------------------------------------------------------------------------

fn props_vault() -> V {
    let v = V::new();
    v.write("Tasks/One.md", "---\nstatus: open\nrating: 5\ndone: true\ndue: 2026-12-01\naliases: [Plan, Roadmap]\nrelated: \"[[Two]]\"\ncreated_at: 2020-01-01T00:00:00Z\n---\nBudget meeting notes.\n");
    v.write(
        "Tasks/Two.md",
        "---\nstatus: Closed\nrating: 3\ndone: false\ndue: 2027-02-01\n---\nBudget follow up.\n",
    );
    v.write(
        "Tasks/Three.md",
        "---\nrating: 5.0\n---\nNo status here, budget too.\n",
    );
    v.write(
        "Other/Four.md",
        "---\nstatus: open\n---\nUnrelated words.\n",
    );
    v.write("Other/paper.pdf", "%PDF-1.4 not really a pdf\n");
    v
}

fn filtered(index: &Arc<Index>, q: &str, w: &str) -> Result<Vec<String>, IndexError> {
    let o = SearchOptions {
        bases_filter: Some(w.to_string()),
        ..Default::default()
    };
    let page = search_filtered(index, q, &o)?;
    let mut p: Vec<String> = page.hits.iter().map(|h| h.path.clone()).collect();
    p.sort();
    Ok(p)
}

use std::sync::Arc;

#[test]
fn where_alone_lists_the_files_the_filter_accepts_with_no_snippets() {
    let v = props_vault();
    let index = Arc::new(v.index());
    let o = SearchOptions {
        bases_filter: Some("status == \"open\"".into()),
        ..Default::default()
    };
    let page = search_filtered(&index, "", &o).unwrap();
    assert_eq!(page.total, 2);
    assert!(page
        .hits
        .iter()
        .all(|h| h.snippets.is_empty() && h.score == 0.0));
    assert_eq!(
        filtered(&index, "", "status == \"open\"").unwrap(),
        ["Other/Four.md", "Tasks/One.md"]
    );
}

#[test]
fn where_is_anded_with_the_text_the_scope_and_the_boolean_query() {
    let v = props_vault();
    let index = Arc::new(v.index());
    assert_eq!(
        filtered(&index, "budget", "status == \"open\"").unwrap(),
        ["Tasks/One.md"]
    );
    assert_eq!(
        filtered(&index, "budget OR unrelated", "status == \"open\"").unwrap(),
        ["Other/Four.md", "Tasks/One.md"]
    );
    assert_eq!(
        filtered(
            &index,
            "(budget OR unrelated) -path:Other",
            "status == \"open\""
        )
        .unwrap(),
        ["Tasks/One.md"]
    );
    // the search's own scope narrows what the engine looks at
    let o = SearchOptions {
        folder: Some("Other".into()),
        bases_filter: Some("status == \"open\"".into()),
        ..Default::default()
    };
    assert_eq!(search_filtered(&index, "", &o).unwrap().total, 1);
    // text and properties are only ANDed: a word the filtered files lack finds nothing
    assert!(filtered(&index, "unrelated", "rating == 5")
        .unwrap()
        .is_empty());
}

#[test]
fn where_compares_each_property_type_the_way_bases_does() {
    let v = props_vault();
    let index = Arc::new(v.index());
    let w = |e: &str| filtered(&index, "", e).unwrap();
    // string: exact (Bases equality is case-sensitive), a missing property is null
    assert_eq!(w("status == \"Closed\""), ["Tasks/Two.md"]);
    assert!(w("status == \"closed\"").is_empty());
    assert_eq!(w("status.lower() == \"closed\""), ["Tasks/Two.md"]);
    // number: 5 and 5.0 are the same number
    assert_eq!(w("rating == 5"), ["Tasks/One.md", "Tasks/Three.md"]);
    assert_eq!(
        w("rating > 4 && rating < 6"),
        ["Tasks/One.md", "Tasks/Three.md"]
    );
    // boolean
    assert_eq!(w("done == true"), ["Tasks/One.md"]);
    assert_eq!(w("done == false"), ["Tasks/Two.md"]);
    // date
    assert_eq!(w("due < date(\"2027-01-01\")"), ["Tasks/One.md"]);
    // list contains
    assert_eq!(w("aliases.contains(\"Plan\")"), ["Tasks/One.md"]);
    assert_eq!(w("aliases.contains(\"Nope\")").len(), 0);
    // link
    assert_eq!(w("related.asFile().basename == \"Two\""), ["Tasks/One.md"]);
    // file fields work for every kind, a PDF has no properties
    assert_eq!(w("file.ext == \"pdf\""), ["Other/paper.pdf"]);
    assert!(!w("status == \"open\"").contains(&"Other/paper.pdf".to_string()));
    // Writer's created_at is a property like another
    assert_eq!(w("created_at < date(\"2021-01-01\")"), ["Tasks/One.md"]);
    // the engine's own tag pushdown and functions
    assert_eq!(
        w("file.inFolder(\"Other\") && status == \"open\""),
        ["Other/Four.md"]
    );
}

#[test]
fn where_errors_are_explicit_and_carry_the_expression_and_the_cause() {
    let v = props_vault();
    let index = Arc::new(v.index());
    let IndexError::Invalid(msg) = filtered(&index, "", "status ==").unwrap_err() else {
        panic!("a syntax error is Invalid");
    };
    assert!(
        msg.contains("where `status ==`") && msg.contains("column"),
        "{msg}"
    );
    let IndexError::Invalid(msg) = filtered(&index, "budget", "nosuchfunction(1)").unwrap_err()
    else {
        panic!("an evaluation error is Invalid");
    };
    assert!(msg.contains("nosuchfunction"), "{msg}");
    // an unresolved filter never silently searches without it
    let o = SearchOptions {
        bases_filter: Some("rating == 5".into()),
        ..Default::default()
    };
    assert!(v.index().search("budget", &o).is_err());
}

#[test]
fn where_works_with_the_bases_feature_off() {
    // the feature switch closes the `base` file kind's gate (`Policy.features_off`); `where` reaches
    // only the core engine in `crate::bases`, so it still answers
    let v = props_vault();
    let index = Arc::new(v.index());
    let off = crate::code_files::Policy {
        features_off: ["bases".to_string()].into(),
        ..Default::default()
    };
    *index.shared.policy_override.lock() = Some(off);
    index.refresh_blocking().unwrap();
    assert_eq!(
        filtered(&index, "", "status == \"open\"").unwrap(),
        vec!["Other/Four.md".to_string(), "Tasks/One.md".to_string()]
    );
    // and the grep: this file names no feature and no Tauri type
    let src = include_str!("search_where.rs");
    assert!(!src.contains("features::") && !src.contains("tauri"));
}

#[test]
fn a_filter_with_only_negated_words_is_a_filter_query_not_a_text_one() {
    let v = budget_vault();
    let index = v.index();
    let page = search(&index, "tag:budget -draft");
    assert_eq!(page.total, 2);
    assert!(page
        .hits
        .iter()
        .all(|h| h.snippets.is_empty() && h.score == 0.0));
}

#[test]
fn a_file_found_only_through_a_filter_branch_is_kept_unscored_and_unflagged_under_case() {
    let v = budget_vault();
    let index = v.index();
    let case = SearchOptions {
        case_sensitive: true,
        ..Default::default()
    };
    let page = index.search("tag:budget OR waste", &case).unwrap();
    let bill = page
        .hits
        .iter()
        .find(|h| h.path.ends_with("Bill.md"))
        .unwrap();
    assert_eq!(bill.score, 0.0);
    assert!(bill.snippets.is_empty() && !bill.stale);
    let r = relevance(&page.hits, true);
    let i = page
        .hits
        .iter()
        .position(|h| h.path.ends_with("Bill.md"))
        .unwrap();
    assert_eq!((r[i].kind, r[i].score), (MatchKind::Filter, None));
}

#[test]
fn an_unknown_function_in_where_is_an_error_even_when_no_file_could_reach_it() {
    let v = props_vault();
    let index = Arc::new(v.index());
    let IndexError::Invalid(msg) =
        filtered(&index, "zzzznomatch", "nosuchfunction(1)").unwrap_err()
    else {
        panic!("Invalid");
    };
    assert!(msg.contains("unknown function nosuchfunction()"), "{msg}");
    let IndexError::Invalid(msg) =
        filtered(&index, "zzzznomatch", "status.nosuchmethod()").unwrap_err()
    else {
        panic!("Invalid");
    };
    assert!(msg.contains("nosuchmethod"), "{msg}");
}

#[test]
fn deeply_nested_not_is_bounded_like_parentheses() {
    let v = budget_vault();
    let index = v.index();
    let q = format!("{}waste", "NOT ".repeat(200));
    assert!(matches!(
        index.search(&q, &SearchOptions::default()),
        Err(IndexError::Invalid(_))
    ));
}

#[test]
fn an_explicit_and_ends_a_run_of_alternative_filters() {
    use super::search_query::{parse_query, Expr};
    // `kind:pdf` stays required: only filters of one run are alternatives
    let Expr::And(v) = parse_query("kind:pdf AND tag:budget kind:code", false).unwrap() else {
        panic!("an AND of three");
    };
    assert_eq!(v.len(), 3, "{v:?}");
    assert!(v.iter().all(|e| matches!(e, Expr::Filter(_))));
    // the implicit run is still alternatives
    assert!(matches!(
        parse_query("kind:pdf kind:code", false).unwrap(),
        Expr::Or(_)
    ));
}

#[test]
fn a_bad_where_is_an_error_even_when_the_query_selects_nothing() {
    let v = props_vault();
    let index = Arc::new(v.index());
    for (q, w, what) in [
        ("zzzznomatch", "file.hasTag()", "does not take 0"),
        ("-draft", "nosuchfunction(1)", "unknown function"),
        ("-draft", "status ==", "column"),
    ] {
        let IndexError::Invalid(msg) = filtered(&index, q, w).unwrap_err() else {
            panic!("{w}: Invalid");
        };
        assert!(msg.contains(what), "{w}: {msg}");
    }
}

#[test]
fn case_keeps_a_file_a_filter_branch_accepts_even_when_its_text_has_another_spelling() {
    let v = V::new();
    v.write(
        "A.md",
        "---\ntags: [budget]\n---\nonly lowercase waste here\n",
    );
    v.write("B.md", "no tag, lowercase waste too\n");
    v.write("C.md", "Waste with the capital\n");
    let index = v.index();
    let case = SearchOptions {
        case_sensitive: true,
        ..Default::default()
    };
    let page = index.search("Waste OR tag:budget", &case).unwrap();
    let paths: Vec<&str> = page.hits.iter().map(|h| h.path.as_str()).collect();
    assert!(paths.contains(&"A.md"), "{paths:?}");
    assert!(paths.contains(&"C.md"), "{paths:?}");
    assert!(!paths.contains(&"B.md"), "{paths:?}");
    let a = page.hits.iter().find(|h| h.path == "A.md").unwrap();
    assert!(a.snippets.is_empty() && a.score == 0.0);
}
