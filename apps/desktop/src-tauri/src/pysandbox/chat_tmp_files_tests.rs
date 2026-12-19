//! The chat's temp storage tools' module (ADR 2026-12-18), over real folders: every refusal, a link
//! and a hard link planted inside, paging at a character boundary, the bounds, two chats.

use super::*;
use crate::pysandbox::chat_tmp::ChatTemp;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

/// A chat's storage under a fresh app data folder.
fn storage() -> (tempfile::TempDir, ChatTemp) {
    let data = tempfile::tempdir().unwrap();
    let dir = data.path().canonicalize().unwrap();
    let temp = ChatTemp::make(&dir).unwrap();
    (data, temp)
}

fn text(read: Read) -> Page {
    match read {
        Read::Text(page) => page,
        other => panic!("not text: {other:?}"),
    }
}

fn refused<T: std::fmt::Debug>(r: Result<T, String>) -> String {
    r.expect_err("must be refused")
}

#[test]
fn a_written_file_is_read_back_and_a_leading_tmpdir_is_the_same_path() {
    let (_d, t) = storage();
    let done = write(t.root(), "out/deep/a.csv", b"x,y\n1,2\n").unwrap();
    assert_eq!(
        done,
        Written {
            size: 8,
            replaced: false
        }
    );
    // parents made, owner-only, and no temp file left behind
    let on_disk = t.path().join("out/deep");
    assert!(on_disk.join("a.csv").is_file());
    assert_eq!(fs::read_dir(&on_disk).unwrap().count(), 1);
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&on_disk), 0o700);
        assert_eq!(mode(&on_disk.join("a.csv")), 0o600);
    }
    for given in [
        "out/deep/a.csv",
        "$TMPDIR/out/deep/a.csv",
        "./out//deep/a.csv",
        // doubled slashes after the prefix read like those in the middle of a path
        "$TMPDIR//out/deep/a.csv",
        "$TMPDIR///out//deep/a.csv",
    ] {
        assert_eq!(
            text(read(t.root(), given, None, None).unwrap()).text,
            "x,y\n1,2\n",
            "{given}"
        );
    }
    // a second write replaces it
    let again = write(t.root(), "$TMPDIR/out/deep/a.csv", b"new").unwrap();
    assert!(again.replaced);
    assert_eq!(fs::read(on_disk.join("a.csv")).unwrap(), b"new");
}

#[test]
fn an_absolute_path_a_dotdot_an_empty_name_and_a_nul_are_refused() {
    let (_d, t) = storage();
    for bad in ["/etc/hosts", "//a", "../x", "a/../b", "a/..", "", "a\0b"] {
        for call in [
            refused(read(t.root(), bad, None, None)),
            refused(write(t.root(), bad, b"x")),
        ] {
            assert!(!call.is_empty() && !call.contains('\n'), "{bad:?}: {call}");
        }
    }
    // an empty name is a file needed, not the storage's top
    assert!(refused(read(t.root(), "", None, None)).contains("file name"));
    assert!(refused(read(t.root(), "$TMPDIR", None, None)).contains("file name"));
    // the folder tools take the top as empty or `$TMPDIR`
    assert!(list(t.root(), "").is_ok() && list(t.root(), "$TMPDIR").is_ok());
    assert!(refused(list(t.root(), "..")).contains(".."));
    assert!(refused(list(t.root(), "/")).contains("absolute"));
    // nothing was made outside by a refused write
    assert!(!t.path().parent().unwrap().join("x").exists());
}

#[test]
fn a_link_planted_by_a_script_is_never_followed_at_any_step() {
    let (_d, t) = storage();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), "private").unwrap();
    fs::create_dir(outside.path().join("sub")).unwrap();
    // as the file, as a folder, and as a folder in the middle of the way
    symlink(
        outside.path().join("secret.txt"),
        t.path().join("file-link"),
    )
    .unwrap();
    symlink(outside.path(), t.path().join("dir-link")).unwrap();
    fs::create_dir(t.path().join("real")).unwrap();
    symlink(outside.path(), t.path().join("real/inner")).unwrap();
    for path in ["file-link", "dir-link/secret.txt", "real/inner/secret.txt"] {
        let why = refused(read(t.root(), path, None, None));
        assert!(why.contains("link"), "{path}: {why}");
        assert!(!why.contains("private"));
    }
    for path in ["dir-link", "real/inner", "real/inner/sub"] {
        assert!(refused(list(t.root(), path)).contains("link"), "{path}");
    }
    // a write through a link, or into a folder behind one, writes nothing outside
    for path in [
        "file-link",
        "dir-link/new.txt",
        "real/inner/new.txt",
        "real/inner/deep/a",
    ] {
        refused(write(t.root(), path, b"overwritten"));
    }
    assert_eq!(
        fs::read_to_string(outside.path().join("secret.txt")).unwrap(),
        "private"
    );
    assert!(!outside.path().join("new.txt").exists());
    assert!(!outside.path().join("deep").exists());
    // the listing names a link as a link, and does not follow it
    let top = list(t.root(), "").unwrap();
    let kinds: Vec<(&str, Kind)> = top
        .items
        .iter()
        .map(|i| (i.name.as_str(), i.kind))
        .collect();
    assert!(kinds.contains(&("file-link", Kind::Link)) && kinds.contains(&("real", Kind::Folder)));
}

#[test]
fn a_hard_linked_file_is_refused_to_read_and_never_written_through() {
    let (_d, t) = storage();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("elsewhere.txt");
    fs::write(&target, "outside data").unwrap();
    fs::hard_link(&target, t.path().join("hard.txt")).unwrap();
    let why = refused(read(t.root(), "hard.txt", None, None));
    assert!(why.contains("hard link"), "{why}");
    assert!(refused(write(t.root(), "hard.txt", b"changed")).contains("hard link"));
    assert_eq!(fs::read_to_string(&target).unwrap(), "outside data");
}

#[test]
fn a_special_file_and_a_folder_are_refused_to_read() {
    let (_d, t) = storage();
    let fifo = std::ffi::CString::new(t.path().join("pipe").to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path we own
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    // returns at once: a pipe is refused by its type, never waited on
    assert!(refused(read(t.root(), "pipe", None, None)).contains("special"));
    assert!(refused(write(t.root(), "pipe", b"x")).contains("special"));
    fs::create_dir(t.path().join("folder")).unwrap();
    assert!(refused(read(t.root(), "folder", None, None)).contains("folder"));
    assert!(refused(write(t.root(), "folder", b"x")).contains("folder"));
    assert!(refused(read(t.root(), "missing.txt", None, None)).contains("no such"));
}

#[test]
fn a_folder_that_is_no_longer_the_one_made_refuses_every_call() {
    let (_d, t) = storage();
    write(t.root(), "a", b"a").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("a"), "from elsewhere").unwrap();
    let root = t.root().clone();
    let moved = t.path().with_file_name("moved");
    fs::rename(t.path(), &moved).unwrap();
    symlink(elsewhere.path(), t.path()).unwrap();
    assert_eq!(refused(read(&root, "a", None, None)), chat_tmp::REPLACED);
    assert_eq!(refused(list(&root, "")), chat_tmp::REPLACED);
    assert_eq!(refused(write(&root, "b", b"b")), chat_tmp::REPLACED);
    assert!(!elsewhere.path().join("b").exists());
    // the chat ended: nothing is inside any more
    fs::remove_file(t.path()).unwrap();
    fs::rename(&moved, t.path()).unwrap();
    t.end();
    assert!(read(t.root(), "a", None, None).is_err());
}

#[test]
fn text_pages_at_a_character_boundary_with_the_total_and_the_next_offset() {
    let (_d, t) = storage();
    // two-byte, three-byte and four-byte characters between ASCII
    let body: String = "aé€😀b".repeat(40_000);
    fs::write(t.path().join("big.txt"), &body).unwrap();
    assert!(body.len() > MAX_TEXT_BYTES * 2);
    let mut got = String::new();
    let mut offset = 0u64;
    let mut pages = 0;
    loop {
        let page = text(read(t.root(), "big.txt", Some(offset), None).unwrap());
        // always a whole number of characters, at most a page, the size said every time
        // with no limit a page is the default one, a third of the most
        assert!(page.text.len() <= DEFAULT_TEXT_BYTES, "{}", page.text.len());
        assert_eq!(page.total, body.len() as u64);
        assert_eq!(page.offset, offset);
        assert_eq!(page.end, offset + page.text.len() as u64);
        got.push_str(&page.text);
        pages += 1;
        match page.next {
            Some(next) => {
                assert_eq!(next, offset + page.text.len() as u64);
                offset = next;
            }
            None => break,
        }
    }
    assert_eq!(got, body);
    assert!(pages >= 3);
    // `limit` may still ask for a page as large as the most, and no larger
    let page = text(read(t.root(), "big.txt", None, Some(MAX_TEXT_BYTES as u64)).unwrap());
    assert!(page.text.len() > DEFAULT_TEXT_BYTES && page.text.len() <= MAX_TEXT_BYTES);
    // a small limit still moves forward, a character at a time at the least
    let page = text(read(t.root(), "big.txt", Some(0), Some(1)).unwrap());
    assert!(!page.text.is_empty() && page.text.len() <= MIN_PAGE_BYTES);
    // an offset inside a character starts at the next one
    let inside = body.find('€').unwrap() as u64 + 1;
    let page = text(read(t.root(), "big.txt", Some(inside), Some(20)).unwrap());
    assert_eq!(page.offset, inside + 2, "skips the rest of the euro sign");
    assert!(body[page.offset as usize..].starts_with(&page.text));
    // past the end is said with the size; the end exactly is an empty last page
    let why = refused(read(t.root(), "big.txt", Some(body.len() as u64 + 1), None));
    assert!(why.contains(&body.len().to_string()), "{why}");
    let last = text(read(t.root(), "big.txt", Some(body.len() as u64), None).unwrap());
    assert!(last.text.is_empty() && last.next.is_none());
    // the limit asked for is never more than a page
    let page = text(read(t.root(), "big.txt", None, Some(u64::MAX)).unwrap());
    assert!(page.text.len() <= MAX_TEXT_BYTES);
    // an empty file is empty text
    fs::write(t.path().join("empty"), "").unwrap();
    let page = text(read(t.root(), "empty", None, None).unwrap());
    assert!(page.text.is_empty() && page.next.is_none());
}

/// For every offset and a range of small limits, a page is the file's bytes from its start (the
/// offset, or the next character when that is inside one) to its end, with no character cut at
/// either end and no byte changed, and `next` is exactly where it ended: pages joined from an
/// offset on are the rest of the text, minus nothing (`"😀ééé"` at offset 1, limit 5 once lost
/// a character).
#[test]
fn pages_never_start_or_end_inside_a_character_and_join_into_the_text() {
    let (_d, t) = storage();
    for body in ["😀ééé", "aé€😀b€é😀😀x", "ééééééé", "€€€", "a"] {
        fs::write(t.path().join("m.txt"), body).unwrap();
        for limit in MIN_PAGE_BYTES as u64..=11 {
            for offset in 0..=body.len() as u64 {
                let page = text(read(t.root(), "m.txt", Some(offset), Some(limit)).unwrap());
                assert!(
                    body.is_char_boundary(page.offset as usize)
                        && body.is_char_boundary(page.end as usize),
                    "{body:?} {offset} {limit}: {}..{}",
                    page.offset,
                    page.end
                );
                // the start is the offset or the next character
                let start = (offset as usize..=body.len())
                    .find(|i| body.is_char_boundary(*i))
                    .unwrap();
                assert_eq!(page.offset, start as u64, "{body:?} {offset} {limit}");
                assert_eq!(page.text, body[start..page.end as usize]);
                assert!(page.text.len() as u64 <= limit);
                assert_eq!(page.end, page.offset + page.text.len() as u64);
                let rest = body.len() as u64 - page.end;
                assert_eq!(page.next, (rest > 0).then_some(page.end));
                // a page that is not the last holds a character (the file moves forward)
                assert!(
                    rest == 0 || !page.text.is_empty(),
                    "{body:?} {offset} {limit}"
                );
            }
            // from the start, following `next`, the pages are the text
            let (mut joined, mut at) = (String::new(), 0u64);
            loop {
                let page = text(read(t.root(), "m.txt", Some(at), Some(limit)).unwrap());
                joined.push_str(&page.text);
                match page.next {
                    Some(n) => at = n,
                    None => break,
                }
            }
            assert_eq!(joined, body, "limit {limit}");
        }
    }
    let one = "😀ééé";
    fs::write(t.path().join("one.txt"), one).unwrap();
    let page = text(read(t.root(), "one.txt", Some(1), Some(5)).unwrap());
    assert_eq!((page.text.as_str(), page.offset, page.end), ("éé", 4, 8));
    let page = text(read(t.root(), "one.txt", Some(8), Some(5)).unwrap());
    assert_eq!(page.text, "é");
}

/// A file that starts as text and holds bytes that are not UTF-8 later is not given back as text
/// with them replaced: the page that holds them is the file as it is, by the binary rule (whole up
/// to the bound, else refused with its size and type), and a page before them is still text.
#[test]
fn a_page_that_is_not_valid_utf8_is_given_back_as_binary_never_with_bytes_replaced() {
    let (_d, t) = storage();
    let mut file = vec![b'a'; SNIFF_BYTES];
    file.extend(std::iter::repeat_n(0xFFu8, 10_000));
    fs::write(t.path().join("late.bin"), &file).unwrap();
    // the whole of it is one page: not text, so it is the bytes, whole
    match read(t.root(), "late.bin", None, None).unwrap() {
        Read::Binary { mime, bytes } => {
            assert_eq!(mime, "application/octet-stream");
            assert_eq!(bytes, file);
        }
        other => panic!("{other:?}"),
    }
    // a page of the clean part reads as text, and the next one (the bad bytes) as the whole file
    let clean = text(read(t.root(), "late.bin", Some(0), Some(4096)).unwrap());
    assert_eq!(clean.text.len(), 4096);
    assert!(matches!(
        read(t.root(), "late.bin", Some(SNIFF_BYTES as u64), Some(4096)).unwrap(),
        Read::Binary { .. }
    ));
    // the expansion of lossy decoding (one byte to three) cannot overflow a page: a page is the
    // bytes asked for, at most `MAX_TEXT_BYTES`, or the file whole as binary
    let mut big = vec![b'a'; SNIFF_BYTES];
    big.extend(std::iter::repeat_n(0xFFu8, 188_416));
    fs::write(t.path().join("big.bin"), &big).unwrap();
    assert!(matches!(
        read(t.root(), "big.bin", Some(0), Some(196_608)).unwrap(),
        Read::Binary { bytes, .. } if bytes == big
    ));
    // over the binary bound: refused with its size and type
    let mut huge = vec![b'a'; SNIFF_BYTES];
    huge.extend(std::iter::repeat_n(0xFFu8, MAX_BINARY_BYTES as usize));
    fs::write(t.path().join("huge.bin"), &huge).unwrap();
    let why = refused(read(t.root(), "huge.bin", None, None));
    assert!(
        why.contains(&huge.len().to_string()) && why.contains("application/octet-stream"),
        "{why}"
    );
    // a stray continuation byte where a page starts is not text either
    fs::write(
        t.path().join("stray"),
        [0x80u8, 0x80, 0x80, 0x80, 0x80, b'a'],
    )
    .unwrap();
    assert!(matches!(
        read(t.root(), "stray", None, None).unwrap(),
        Read::Binary { .. }
    ));
}

#[test]
fn an_image_and_other_binary_come_whole_with_the_type_sniffed_from_the_bytes() {
    let (_d, t) = storage();
    let png = [
        &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a][..],
        &[1u8; 64],
    ]
    .concat();
    // the name says text; the bytes say image
    write(t.root(), "plot.txt", &png).unwrap();
    match read(t.root(), "plot.txt", None, None).unwrap() {
        Read::Image { mime, bytes } => {
            assert_eq!((mime.as_str(), bytes), ("image/png", png.clone()))
        }
        other => panic!("{other:?}"),
    }
    // and the other way round: a text file called .png is text
    write(t.root(), "notes.png", b"just words").unwrap();
    assert_eq!(
        text(read(t.root(), "notes.png", None, None).unwrap()).text,
        "just words"
    );
    // an image a model cannot read is a resource, not an image
    let bmp = [&b"BM"[..], &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]].concat();
    write(t.root(), "x.bin", &bmp).unwrap();
    assert!(matches!(
        read(t.root(), "x.bin", None, None).unwrap(),
        Read::Binary { ref mime, .. } if mime == "image/bmp"
    ));
    write(t.root(), "doc.pdf", b"%PDF-1.7 \x00\x01 binary").unwrap();
    assert!(matches!(
        read(t.root(), "doc.pdf", None, None).unwrap(),
        Read::Binary { ref mime, .. } if mime == "application/pdf"
    ));
    write(t.root(), "blob", &[0u8, 159, 146, 150]).unwrap();
    assert!(matches!(
        read(t.root(), "blob", None, None).unwrap(),
        Read::Binary { ref mime, .. } if mime == "application/octet-stream"
    ));
    // SVG is text a model reads as text
    write(t.root(), "a.svg", b"<svg xmlns='x'></svg>").unwrap();
    assert!(matches!(
        read(t.root(), "a.svg", None, None).unwrap(),
        Read::Text(_)
    ));
}

#[test]
fn an_image_is_capped_by_its_base64_size_at_five_mib_and_other_binary_by_its_own_bytes() {
    let (_d, t) = storage();
    let png = |len: u64| {
        let mut b = vec![0u8; len as usize];
        b[..8].copy_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        b
    };
    // the model API takes an image up to 5 MiB as base64, which is 3.75 MiB of bytes
    assert_eq!(MAX_IMAGE_BYTES, 15 * (1 << 18));
    assert_eq!(MAX_IMAGE_BYTES.div_ceil(3) * 4, MAX_BINARY_BYTES);
    fs::write(t.path().join("ok.png"), png(MAX_IMAGE_BYTES)).unwrap();
    assert!(matches!(
        read(t.root(), "ok.png", None, None).unwrap(),
        Read::Image { bytes, .. } if bytes.len() as u64 == MAX_IMAGE_BYTES
    ));
    fs::write(t.path().join("big.png"), png(MAX_IMAGE_BYTES + 1)).unwrap();
    let why = refused(read(t.root(), "big.png", None, None));
    assert!(
        why.contains(&(MAX_IMAGE_BYTES + 1).to_string())
            && why.contains("image/png")
            && why.contains("cut or convert"),
        "{why}"
    );
    // a binary that is no image keeps the 5 MiB of raw bytes: the same size passes
    let mut pdf = vec![0u8; (MAX_IMAGE_BYTES + 1) as usize];
    pdf[..5].copy_from_slice(b"%PDF-");
    pdf[5] = 0;
    fs::write(t.path().join("doc.pdf"), &pdf).unwrap();
    assert!(matches!(
        read(t.root(), "doc.pdf", None, None).unwrap(),
        Read::Binary { ref mime, .. } if mime == "application/pdf"
    ));
}

#[test]
fn a_binary_over_five_mib_is_refused_with_its_size_and_type_and_a_write_over_it_too() {
    let (_d, t) = storage();
    let mut big = vec![0u8; MAX_BINARY_BYTES as usize + 1];
    big[..8].copy_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    fs::write(t.path().join("big.png"), &big).unwrap();
    let why = refused(read(t.root(), "big.png", None, None));
    assert!(
        why.contains(&big.len().to_string()) && why.contains("image/png") && why.contains("script"),
        "{why}"
    );
    // exactly five MiB goes through, both ways
    let exact = vec![0u8; MAX_BINARY_BYTES as usize];
    write(t.root(), "exact.bin", &exact).unwrap();
    assert!(matches!(
        read(t.root(), "exact.bin", None, None).unwrap(),
        Read::Binary { bytes, .. } if bytes.len() == exact.len()
    ));
    let why = refused(write(t.root(), "over.bin", &big));
    assert!(why.contains("5 MiB"), "{why}");
    assert!(!t.path().join("over.bin").exists());
}

#[test]
fn a_listing_shows_a_level_with_sizes_kinds_times_and_counts_the_rest() {
    let (_d, t) = storage();
    write(t.root(), "b.txt", b"12345").unwrap();
    write(t.root(), "a/inner.txt", b"x").unwrap();
    let top = list(t.root(), "").unwrap();
    let rows: Vec<(&str, Kind, u64)> = top
        .items
        .iter()
        .map(|i| (i.name.as_str(), i.kind, i.size))
        .collect();
    // by name, one level, a folder as a folder
    assert_eq!(rows[0].0, "a");
    assert_eq!(rows[0].1, Kind::Folder);
    assert_eq!(rows[1], ("b.txt", Kind::File, 5));
    assert!(top.items.iter().all(|i| i.modified > 1_600_000_000));
    assert_eq!(
        (top.more, top.unread, top.cap),
        (0, false, chat_tmp::CAP_BYTES)
    );
    assert!(top.used.unwrap().bytes > 0);
    assert_eq!(
        list(t.root(), "$TMPDIR/a").unwrap().items[0].name,
        "inner.txt"
    );
    // the rest is counted
    for i in 0..MAX_LISTED + 5 {
        fs::write(t.path().join("many").join(i.to_string()), "").unwrap_or_else(|_| {
            fs::create_dir_all(t.path().join("many")).unwrap();
            fs::write(t.path().join("many").join(i.to_string()), "").unwrap();
        });
    }
    let many = list(t.root(), "many").unwrap();
    assert_eq!((many.items.len(), many.more), (MAX_LISTED, 5));
    assert!(refused(list(t.root(), "b.txt")).contains("folder"));
}

#[test]
fn a_write_looks_at_the_storages_room_first_so_a_full_folder_writes_nothing() {
    let (_d, t) = storage();
    write(t.root(), "kept.bin", &vec![1u8; 40 << 10]).unwrap();
    // over a tiny cap: refused with the full-folder line a run gets, and nothing is written
    let line = refused(write_within(
        t.root(),
        "more.bin",
        b"x",
        32 << 10,
        chat_tmp::MAX_ENTRIES,
    ));
    assert!(line.contains("$TMPDIR"), "{line}");
    assert!(!line.contains(t.path().to_str().unwrap()), "{line}");
    let names: Vec<String> = fs::read_dir(t.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["kept.bin"], "no file and no half-written temp file");
    // the same write passes at the real cap, so the cap is what refused it
    write_within(
        t.root(),
        "more.bin",
        b"x",
        chat_tmp::CAP_BYTES,
        chat_tmp::MAX_ENTRIES,
    )
    .unwrap();
    // an ended chat or a replaced folder is refused before any room is looked at
    let (_d2, gone) = storage();
    gone.end();
    assert_eq!(refused(write(gone.root(), "a", b"a")), chat_tmp::REPLACED);
}

/// A write that would pass the byte cap, or the entry bound, is refused: what it adds (its blocks,
/// its entry and every folder of its path) counts, not only what is already there, so a successful
/// write never leaves the folder one the next run refuses.
#[test]
fn a_write_that_would_pass_the_byte_cap_or_the_entry_bound_is_refused() {
    let (_d, t) = storage();
    let cap = 64 << 10;
    let wide = chat_tmp::MAX_ENTRIES;
    write(t.root(), "kept.bin", &vec![1u8; 40 << 10]).unwrap();
    // under the cap now, over it with the write: refused, nothing written
    let line = refused(write_within(
        t.root(),
        "big.bin",
        &vec![2u8; 40 << 10],
        cap,
        wide,
    ));
    assert!(line.contains("is full"), "{line}");
    assert!(!t.path().join("big.bin").exists());
    // a write that fits goes through, and the folder is still one a run is given
    write_within(t.root(), "ok.bin", &vec![3u8; 8 << 10], cap, wide).unwrap();
    t.root().check_room_within(cap, wide).unwrap();
    // a replacement counts what it writes beside the old file (its temp file is the peak)
    assert!(refused(write_within(
        t.root(),
        "kept.bin",
        &vec![4u8; 40 << 10],
        cap,
        wide
    ))
    .contains("is full"));
    assert_eq!(fs::read(t.path().join("kept.bin")).unwrap()[0], 1);
    // a write bigger than the cap alone is refused even in an empty folder
    let (_d2, empty) = storage();
    assert!(refused(write_within(
        empty.root(),
        "x.bin",
        &vec![0u8; 8 << 10],
        4 << 10,
        wide
    ))
    .contains("is full"));
    // entries: the file and each new folder of its path count
    let (_d3, few) = storage();
    write_within(few.root(), "a", b"x", chat_tmp::CAP_BYTES, 3).unwrap();
    write_within(few.root(), "b", b"x", chat_tmp::CAP_BYTES, 3).unwrap();
    // one entry of room: a file in a new folder takes two
    assert!(refused(write_within(
        few.root(),
        "d/c",
        b"x",
        chat_tmp::CAP_BYTES,
        3
    ))
    .contains("is full"));
    assert!(
        !few.path().join("d").exists(),
        "no folder made for a refused write"
    );
    write_within(few.root(), "c", b"x", chat_tmp::CAP_BYTES, 3).unwrap();
    assert!(
        refused(write_within(few.root(), "e", b"x", chat_tmp::CAP_BYTES, 3)).contains("is full")
    );
    few.root()
        .check_room_within(chat_tmp::CAP_BYTES, 3)
        .unwrap();
}

/// A secret's value reaches the shared folder through a run that was given it, and the scan that
/// removes it runs when the run ends: until then, and after a run that left a process behind,
/// the agent's `list` and `read` are refused (a write returns nothing of the folder, so it is not).
#[test]
fn list_and_read_are_refused_while_a_run_with_a_secret_is_in_flight_or_the_folder_is_tainted() {
    let (_d, t) = storage();
    write(t.root(), "a.txt", b"fine").unwrap();
    {
        let (run, second) = (t.root().begin_secret_run(), t.root().begin_secret_run());
        // scanned, as a run that ended is (a guard dropped unsettled taints the folder)
        run.settle();
        second.settle();
        assert_eq!(refused(list(t.root(), "")), SECRET_RUN);
        assert_eq!(refused(read(t.root(), "a.txt", None, None)), SECRET_RUN);
        assert!(!SECRET_RUN.contains('\n'));
        // a write answers nothing of the folder, and goes on
        write(t.root(), "b.txt", b"also fine").unwrap();
    }
    // both runs ended: the count is back to zero, reads work
    assert_eq!(
        text(read(t.root(), "a.txt", None, None).unwrap()).text,
        "fine"
    );
    assert_eq!(list(t.root(), "").unwrap().items.len(), 2);
    // a process of a run that could not be ended may write after any scan: closed until the chat ends
    t.root().taint();
    assert_eq!(refused(list(t.root(), "")), TAINTED);
    assert_eq!(refused(read(t.root(), "a.txt", None, None)), TAINTED);
    // the line for a run in flight says to try again; the one for a taint must not (it never clears)
    assert!(SECRET_RUN.contains("try again") && !TAINTED.contains("try again"));
    assert!(TAINTED.contains("rest of this chat") && !TAINTED.contains('\n'));
    write(t.root(), "c.txt", b"x").unwrap();
}

/// A secret run that begins after a read's first check and is scanned (settled) before its last
/// one passes both checks as states, yet the read may have collected what the run wrote: the
/// result is refused, nothing of it returned (a read that saw no run at all still works).
#[test]
fn a_read_that_overlaps_a_whole_secret_run_is_refused_though_both_checks_pass() {
    let (_d, t) = storage();
    write(t.root(), "a.txt", b"fine").unwrap();
    let overlapping_run = || {
        let run = t.root().begin_secret_run();
        run.settle();
        drop(run);
    };
    assert!(!t.root().secret_run_in_flight());
    assert_eq!(
        refused(read_with(t.root(), "a.txt", None, None, &overlapping_run)),
        SECRET_RUN
    );
    assert_eq!(
        refused(list_with(t.root(), "", &overlapping_run)),
        SECRET_RUN
    );
    // the run is over and clean: the next read, with no run between its checks, returns the file
    assert_eq!(
        text(read(t.root(), "a.txt", None, None).unwrap()).text,
        "fine"
    );
    assert!(list(t.root(), "").is_ok());
}

#[test]
fn one_chat_cannot_list_read_or_write_another_chats_storage() {
    let data = tempfile::tempdir().unwrap();
    let dir = data.path().canonicalize().unwrap();
    let (a, b) = (ChatTemp::make(&dir).unwrap(), ChatTemp::make(&dir).unwrap());
    write(a.root(), "mine.txt", b"A's").unwrap();
    write(b.root(), "theirs.txt", b"B's").unwrap();
    // each sees only its own, by the relative path (there is no other way to name one)
    assert_eq!(list(a.root(), "").unwrap().items[0].name, "mine.txt");
    assert_eq!(list(b.root(), "").unwrap().items[0].name, "theirs.txt");
    assert!(refused(read(b.root(), "mine.txt", None, None)).contains("no such"));
    // the other's real path, as an absolute path or by climbing to it, is refused
    let other_abs = a.path().join("mine.txt");
    assert!(refused(read(b.root(), other_abs.to_str().unwrap(), None, None)).contains("absolute"));
    let climb = format!(
        "../{}/mine.txt",
        a.path().file_name().unwrap().to_string_lossy()
    );
    assert!(refused(read(b.root(), &climb, None, None)).contains(".."));
    assert!(refused(write(b.root(), &climb, b"overwritten")).contains(".."));
    // and its folder's name as a relative folder is just a missing folder of B's own
    let by_name = a.path().file_name().unwrap().to_string_lossy().into_owned();
    assert!(refused(list(b.root(), &by_name)).contains("no such"));
    write(b.root(), "mine.txt", b"B's own").unwrap();
    assert_eq!(
        fs::read_to_string(a.path().join("mine.txt")).unwrap(),
        "A's"
    );
}
