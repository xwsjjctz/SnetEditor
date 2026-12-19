//! Check selected publication rules from NOTICE.md against tracked paths
//! and their current contents. Run in a clean checkout for release review.
//! These checks do not establish provenance or independent implementation.
//! Forbidden substrings are assembled from fragments to avoid self-matches.

use std::process::Command;

/// `(needle, why)` literal substrings that must not appear in a committed file.
fn forbidden() -> Vec<(String, &'static str)> {
    vec![
        (format!("C:{}Users{}", "\\", "\\"), "hardcoded Windows home"),
        (format!("C:{}Users{}", "/", "/"), "hardcoded Windows home"),
        (
            // The vendor's Chinese brand name: kept out of committed files (see NOTICE.md).
            // Escaped so this file does not match itself.
            format!("\u{4f18}\u{7a33}"),
            "vendor Chinese brand name (clean-room notice, NOTICE.md)",
        ),
        (
            format!("静态{}", "逆向"),
            "internal research term (NOTICE.md)",
        ),
        (
            format!("反{}", "汇编"),
            "names the method instead of the clean-room claim (NOTICE.md)",
        ),
        (
            format!("ghid{}", "ra"),
            "names the tool instead of the clean-room claim (NOTICE.md)",
        ),
        (
            format!("ID{}PI", "A"),
            "names a vendor module symbol (clean-room notice, NOTICE.md)",
        ),
        (
            format!("Rdb{}", "Cfg"),
            "names a vendor module symbol (clean-room notice, NOTICE.md)",
        ),
    ]
}

/// `FUN_` + hex digits: decompiler function symbols. Matched by shape, not as a
/// literal, so this file does not match itself.
fn decompiler_symbol(line: &str) -> bool {
    let needle = format!("{}N_", "FU");
    match line.find(&needle) {
        Some(at) => line[at + needle.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_hexdigit()),
        None => false,
    }
}

/// Check paths before applying text exclusions. An ignored path can still
/// enter the index if a contributor force-adds it.
fn private_material(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    [
        "ref/",
        "tools/",
        "target/",
        "docs/internal/",
        "field-projects/",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix))
        || path == ".agents/skills/snet/references/field-local.md"
        || matches!(
            path.rsplit('.').next(),
            Some(
                "snetcap"
                    | "pcap"
                    | "pcapng"
                    | "bin"
                    | "dll"
                    | "exe"
                    | "chm"
                    | "hdb"
                    | "iec"
                    | "pic"
                    | "dtx"
                    | "db"
            )
        )
        || (path.starts_with("tests/fixtures/") && path.ends_with(".json"))
}

/// Catch long contiguous hex fixtures in Rust sources. A SHA-512 digest
/// occupies 128 digits. Smaller values and other encodings still need review.
fn embedded_hex(line: &str) -> bool {
    line.split(|c: char| !c.is_ascii_hexdigit())
        .any(|word| word.len() > 128)
}

#[test]
fn release_checks_distinguish_fixture_data_from_metadata() {
    assert!(private_material("tests/fixtures/another.CAPTURE.JSON"));
    assert!(private_material("docs/internal/note.md"));
    assert!(private_material("other/raw.SNETCAP"));
    assert!(!private_material("tests/fixtures/snet-io/README.md"));
    assert!(private_material(
        "tests/fixtures/snet-live/cipher-oracle-manifest.json"
    ));
    assert!(private_material(
        "tests/fixtures/snet-io/vendor-conversions.json"
    ));
    assert!(!embedded_hex(&"ab".repeat(64)));
    assert!(embedded_hex(&format!(
        "let sample = \"{}\";",
        "ab".repeat(72)
    )));
}

fn is_text(path: &str) -> bool {
    !path.ends_with(".min.js")
        && !path.ends_with(".min.css")
        && !matches!(
            path.rsplit('.').next(),
            Some("png" | "jpg" | "jpeg" | "gif" | "ico" | "svg" | "bin" | "snetcap" | "lock")
        )
        && !path.contains("/vendor/")
        && !path.contains("/node_modules/")
}

#[test]
fn publication_files_pass_hygiene_checks() {
    let manifest = env!("CARGO_MANIFEST_DIR"); // workspace root (the `snet` package)
    let mut git = Command::new("git");
    git.args(["-C", manifest, "ls-files", "-z", "--cached"]);
    let release = std::env::var("SNET_CHECK_RELEASE").as_deref() == Ok("1");
    if release {
        git.args(["--others", "--exclude-standard"]);
    }
    let output = match git.output() {
        Ok(out) if out.status.success() => out.stdout,
        _ if release => panic!("cannot enumerate release candidates with git ls-files"),
        _ => {
            eprintln!("skipping hygiene scan: git ls-files unavailable");
            return;
        }
    };

    assert!(!output.is_empty(), "empty publication file list");
    let needles = forbidden();
    let mut violations = Vec::new();
    for rel in output.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let rel = String::from_utf8_lossy(rel).into_owned();
        // ls-files also lists unstaged deletions. This scan targets the
        // working tree; a checkout of the index is checked separately in CI.
        let full = std::path::Path::new(manifest).join(&rel);
        if matches!(full.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            continue;
        }
        if private_material(&rel) {
            violations.push(format!(
                "{rel}: private material or unreviewed fixture path"
            ));
            continue;
        }
        if !is_text(&rel) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&full) else {
            violations.push(format!("{rel}: cannot check as UTF-8"));
            continue;
        };
        for (line_no, line) in text.lines().enumerate() {
            for (needle, why) in &needles {
                if line.contains(needle.as_str()) {
                    violations.push(format!("{rel}:{}: {why} (`{needle}`)", line_no + 1));
                }
            }
            if rel.ends_with(".rs") && embedded_hex(line) {
                violations.push(format!(
                    "{rel}:{}: review embedded hex fixture",
                    line_no + 1
                ));
            }
            if decompiler_symbol(line) {
                violations.push(format!(
                    "{rel}:{}: decompiler function symbol (clean-room notice, NOTICE.md)",
                    line_no + 1
                ));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "publication checks failed (see NOTICE.md):\n{}",
        violations.join("\n")
    );
}
