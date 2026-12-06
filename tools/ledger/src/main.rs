//! Regenerates `docs/port-ledger.csv` and `docs/port-ledger.md`: every function in ssbm-rs's
//! symbol table, with what melee-hd did with it.
//!
//! - **ported**: code carries `#[doc(alias = "NAME")]`; **checked** when a leaf-check test calls
//!   `fns::NAME` or `ledger/checks.txt` names a system-level check.
//! - **replaced** (`ledger/replaced.txt`) or **dead** (`ledger/dead.txt`), with a reason.
//! - **unaccounted** otherwise.
//!
//! A name several functions share (each stage's `stageGObj0_OnInit`) is qualified with the
//! function's address, `NAME@8021A8E0`, in aliases and lists alike.
//!
//! Run from the repository root: `cargo run --release -p ledger`. `--check` fails when a ported
//! function has no check or a list names a function that doesn't exist.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use ssbm_rt::Ctx;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Status {
    Checked,
    PortedUnchecked,
    Replaced,
    Dead,
    Unaccounted,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Checked => "ported",
            Status::PortedUnchecked => "ported, unchecked",
            Status::Replaced => "replaced",
            Status::Dead => "dead",
            Status::Unaccounted => "unaccounted",
        }
    }
}

/// Every ssbm-rs unit's functions, found by registering each unit alone.
fn units() -> HashMap<u32, &'static str> {
    let mut of = HashMap::new();
    for (unit, register) in ssbm_game::tu::UNITS {
        let ctx = Ctx::new();
        register(&ctx);
        for addr in ctx.registered() {
            of.insert(addr, *unit);
        }
    }
    of
}

/// `NAME<TAB>text` lines, skipping comments and blanks.
fn list(path: &str) -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    text.lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (name, why) = l
                .split_once('\t')
                .unwrap_or_else(|| panic!("{path}: no tab in {l:?}"));
            (name.to_owned(), why.to_owned())
        })
        .collect()
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    // In name order: directories list in different orders on different file systems, and
    // which file comes first decides some of the ledger's lines.
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n != "target") {
                rust_files(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Strips `//` line comments and nested `/* ... */` block comments from Rust source while
/// preserving line numbers, normal/raw string literals, and char/byte literals (so `'"'`, `b'"'`,
/// and `r#"..."#` never desync string tracking while commented-out `#[doc(alias = "...")]` lines
/// are stripped).
fn strip_comments_only(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut depth = 0usize;
    while i < b.len() {
        if depth > 0 {
            if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
                depth += 1;
                i += 2;
            } else if i + 1 < b.len() && b[i] == b'*' && b[i + 1] == b'/' {
                depth -= 1;
                i += 2;
            } else {
                if b[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'/' {
            i += 2;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            depth = 1;
            i += 2;
            continue;
        }
        // Raw strings: `r"..."`, `r#"..."#`, `br"..."`, `br#"..."#`, `cr"..."`, `cr#"..."#`.
        let raw_start = if b[i] == b'r' {
            Some(i + 1)
        } else if (b[i] == b'b' || b[i] == b'c') && i + 1 < b.len() && b[i + 1] == b'r' {
            Some(i + 2)
        } else {
            None
        };
        if let Some(mut j) = raw_start {
            let mut hashes = 0usize;
            while j < b.len() && b[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < b.len() && b[j] == b'"' {
                let start = i;
                i = j + 1;
                while i < b.len() {
                    if b[i] == b'"' && b[i + 1..].starts_with(&vec![b'#'; hashes]) {
                        i += 1 + hashes;
                        break;
                    }
                    let ch = src[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
                out.push_str(&src[start..i]);
                continue;
            }
        }
        // Normal / byte / C string literal: `"..."`, `b"..."`, `c"..."`.
        let str_quote = if b[i] == b'"' {
            Some(i)
        } else if (b[i] == b'b' || b[i] == b'c') && i + 1 < b.len() && b[i + 1] == b'"' {
            Some(i + 1)
        } else {
            None
        };
        if let Some(q) = str_quote {
            let start = i;
            i = q + 1;
            while i < b.len() {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                    let esc = src[i..].chars().next().unwrap();
                    i += esc.len_utf8();
                } else {
                    let ch = src[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                    if ch == '"' {
                        break;
                    }
                }
            }
            out.push_str(&src[start..i]);
            continue;
        }
        // Char or byte literal (`'x'`, `'\''`, `'"'`, `b'"'`, `'\u{...}'`), avoiding lifetimes (`'a`).
        let char_quote = if b[i] == b'\'' {
            Some(i)
        } else if b[i] == b'b' && i + 1 < b.len() && b[i + 1] == b'\'' {
            Some(i + 1)
        } else {
            None
        };
        if let Some(q) = char_quote
            && q + 1 < b.len()
        {
            if b[q + 1] == b'\\' {
                let start = i;
                let mut j = q + 2;
                if j < b.len() {
                    let esc = src[j..].chars().next().unwrap();
                    j += esc.len_utf8();
                }
                while j < b.len() && b[j] != b'\'' && b[j] != b'\n' {
                    let ch = src[j..].chars().next().unwrap();
                    j += ch.len_utf8();
                }
                if j < b.len() && b[j] == b'\'' {
                    i = j + 1;
                    out.push_str(&src[start..i]);
                    continue;
                }
            } else {
                let ch = src[q + 1..].chars().next().unwrap();
                let after = q + 1 + ch.len_utf8();
                if ch != '\n' && after < b.len() && b[after] == b'\'' {
                    let start = i;
                    i = after + 1;
                    out.push_str(&src[start..i]);
                    continue;
                }
            }
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Every `#[doc(alias = "NAME")]` under `crates/`, by name: where it is.
fn aliases() -> BTreeMap<String, String> {
    let mut files = Vec::new();
    rust_files(Path::new("crates"), &mut files);
    let mut found = BTreeMap::new();
    for f in files {
        let raw = std::fs::read_to_string(&f).unwrap();
        let text = strip_comments_only(&raw);
        for (i, line) in text.lines().enumerate() {
            let mut rest = line;
            while let Some(at) = rest.find("doc(alias = \"") {
                rest = &rest[at + 13..];
                let Some(end) = rest.find('"') else {
                    eprintln!(
                        "ledger: unclosed doc(alias) quote at {}:{}",
                        f.display(),
                        i + 1
                    );
                    break;
                };
                let place = format!("{}:{}", f.display().to_string().replace('\\', "/"), i + 1);
                found.entry(rest[..end].to_owned()).or_insert(place);
                rest = &rest[end..];
            }
        }
    }
    found
}

/// Strips `//` line comments, nested `/* ... */` block comments, string/raw-string literals, and
/// char/byte literals from Rust source so text scans never credit commented-out or literal text.
fn strip_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut depth = 0usize;
    let mut in_str = false;
    while i < b.len() {
        if depth > 0 {
            if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
                depth += 1;
                i += 2;
            } else if i + 1 < b.len() && b[i] == b'*' && b[i + 1] == b'/' {
                depth -= 1;
                i += 2;
            } else {
                if b[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if in_str {
            if b[i] == b'\\' && i + 1 < b.len() {
                i += 2;
                continue;
            }
            if b[i] == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            depth = 1;
            i += 2;
            continue;
        }
        // Raw string / raw byte string: `r"..."`, `r#"..."#`, `br"..."`, `br#"..."#`.
        let raw_r = if b[i] == b'r' {
            Some(i)
        } else if b[i] == b'b' && i + 1 < b.len() && b[i + 1] == b'r' {
            Some(i + 1)
        } else {
            None
        };
        if let Some(r_pos) = raw_r {
            let prev_ident = i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
            if !prev_ident {
                let mut j = r_pos + 1;
                while j < b.len() && b[j] == b'#' {
                    j += 1;
                }
                if j < b.len() && b[j] == b'"' {
                    let hashes = j - (r_pos + 1);
                    j += 1;
                    while j < b.len() {
                        if b[j] == b'"'
                            && j + hashes < b.len()
                            && b[j + 1..=j + hashes].iter().all(|&c| c == b'#')
                        {
                            j += 1 + hashes;
                            break;
                        }
                        if b[j] == b'\n' {
                            out.push('\n');
                        }
                        j += 1;
                    }
                    out.push(' ');
                    i = j;
                    continue;
                }
            }
        }
        // Char or byte literal (`'a'`, `'"'`, `'\''`, `'\x27'`, `b'"'`): skip so `b'"'` doesn't
        // open a string literal, while leaving lifetimes (`'a`) intact.
        if b[i] == b'\'' {
            let mut j = i + 1;
            if j < b.len() && b[j] == b'\\' {
                j += 2;
                while j < b.len() && b[j] != b'\'' && b[j] != b'\n' && j - i <= 12 {
                    j += 1;
                }
                if j < b.len() && b[j] == b'\'' {
                    out.push(' ');
                    i = j + 1;
                    continue;
                }
            } else if j < b.len() && b[j] != b'\'' && b[j] != b'\n' {
                let ch_len = src[j..].chars().next().map_or(1, char::len_utf8);
                if j + ch_len < b.len() && b[j + ch_len] == b'\'' {
                    out.push(' ');
                    i = j + ch_len + 1;
                    continue;
                }
            }
        }
        if b[i] == b'"' {
            in_str = true;
            out.push(' ');
            i += 1;
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Every `fns::NAME(` or `local_fns::NAME(` in leaf-check's tests (ignoring comments, string
/// literals, and partial identifier matches like `xfns::`).
fn leaf_checked() -> BTreeMap<String, String> {
    let mut files = Vec::new();
    rust_files(Path::new("tools/leaf-check/tests"), &mut files);
    let mut found = BTreeMap::new();
    for f in files {
        // A family's file (`tests/leaf/fox.rs`), or its directory's `mod.rs` (`tests/leaf/mpcoll`).
        let named = if f.file_stem().is_some_and(|s| s == "mod") {
            f.parent().unwrap()
        } else {
            f.as_path()
        };
        let test = named.file_stem().unwrap().to_string_lossy().into_owned();
        let raw = std::fs::read_to_string(&f).unwrap();
        let text = strip_comments(&raw);
        let bytes = text.as_bytes();
        for prefix in ["fns::", "local_fns::"] {
            let mut pos = 0usize;
            while let Some(rel) = text[pos..].find(prefix) {
                let at = pos + rel;
                let boundary =
                    at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
                let start = at + prefix.len();
                let end = start
                    + text[start..]
                        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .unwrap_or(text.len() - start);
                if boundary && end > start {
                    found
                        .entry(text[start..end].to_owned())
                        .or_insert(format!("leaf-check {test}"));
                }
                pos = end;
            }
        }
    }
    found
}

fn area(unit: &str) -> String {
    let parts: Vec<&str> = unit.split('/').collect();
    match parts.as_slice() {
        ["melee", sub, ..] => format!("melee/{sub}"),
        [top, ..] => (*top).to_owned(),
        [] => "?".to_owned(),
    }
}

fn main() {
    let check_mode = std::env::args().any(|a| a == "--check");
    let unit_of = units();
    let (replaced, dead, checks) = (
        list("ledger/replaced.txt"),
        list("ledger/dead.txt"),
        list("ledger/checks.txt"),
    );
    let (ported, leaf) = (aliases(), leaf_checked());
    let functions: Vec<(u32, &str)> = ssbm_types::symbols::SYMBOLS
        .iter()
        .filter(|s| s.3 && s.1 > 0)
        .map(|s| (s.0, s.2))
        .collect();
    let mut name_counts: HashMap<&str, usize> = HashMap::new();
    for &(_, name) in &functions {
        *name_counts.entry(name).or_default() += 1;
    }
    let mut names: std::collections::HashSet<String> =
        functions.iter().map(|f| f.1.to_owned()).collect();
    names.extend(functions.iter().map(|f| format!("{}@{:08X}", f.1, f.0)));
    let mut problems = Vec::new();
    for (list_name, l) in [
        ("replaced", &replaced),
        ("dead", &dead),
        ("checks", &checks),
    ] {
        for n in l.keys().filter(|n| !names.contains(*n)) {
            problems.push(format!(
                "ledger/{list_name}.txt names {n}, which ssbm-rs doesn't have"
            ));
        }
    }
    for (n, at) in &ported {
        if !names.contains(n) {
            problems.push(format!("{at} aliases {n}, which ssbm-rs doesn't have"));
        } else if !n.contains('@') && name_counts.get(n.as_str()).copied().unwrap_or(0) > 1 {
            problems.push(format!(
                "{at} uses bare alias {n}, which matches multiple symbols; qualify as {n}@ADDRESS"
            ));
        }
    }

    let mut csv = String::from("address,name,unit,status,where,check\n");
    let mut totals: BTreeMap<Status, usize> = BTreeMap::new();
    let mut by_area: BTreeMap<String, BTreeMap<Status, usize>> = BTreeMap::new();
    for &(addr, name) in &functions {
        let unit = unit_of
            .get(&addr)
            .copied()
            .unwrap_or("(no port in ssbm-rs)");
        let qualified = format!("{name}@{addr:08X}");
        let ambiguous = name_counts.get(name).copied().unwrap_or(0) > 1;
        let check = leaf
            .get(name)
            .filter(|_| !ambiguous)
            .or_else(|| checks.get(&qualified))
            .or_else(|| checks.get(name));
        let ported_at = ported
            .get(&qualified)
            .or_else(|| (!ambiguous).then(|| ported.get(name)).flatten());
        let replaced_why = replaced.get(&qualified).or_else(|| replaced.get(name));
        let dead_why = dead.get(&qualified).or_else(|| dead.get(name));
        let (status, place) = if let Some(at) = ported_at {
            if replaced_why.is_some() {
                problems.push(format!(
                    "{qualified} is both ported at {at} and in ledger/replaced.txt"
                ));
            }
            if dead_why.is_some() {
                problems.push(format!(
                    "{qualified} is both ported at {at} and in ledger/dead.txt"
                ));
            }
            let s = if check.is_some() {
                Status::Checked
            } else {
                Status::PortedUnchecked
            };
            (s, at.clone())
        } else if let Some(why) = replaced_why {
            (Status::Replaced, why.clone())
        } else if let Some(why) = dead_why {
            (Status::Dead, why.clone())
        } else {
            (Status::Unaccounted, String::new())
        };
        if status == Status::PortedUnchecked {
            problems.push(format!("{name} is ported at {place} but nothing checks it"));
        }
        *totals.entry(status).or_default() += 1;
        *by_area
            .entry(area(unit))
            .or_default()
            .entry(status)
            .or_default() += 1;
        let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        writeln!(
            csv,
            "{addr:#010x},{name},{unit},{},{},{}",
            status.name(),
            quote(&place),
            quote(check.map(String::as_str).unwrap_or(""))
        )
        .unwrap();
    }

    let order = [
        Status::Checked,
        Status::PortedUnchecked,
        Status::Replaced,
        Status::Dead,
        Status::Unaccounted,
    ];
    let mut md = String::from(
        "# Port ledger\n\nEvery function in ssbm-rs's symbol table and what melee-hd did with it: ported (code and a check), replaced by a native subsystem, provably dead, or still unaccounted. `cargo run --release -p ledger` regenerates this file and [port-ledger.csv](port-ledger.csv) from the code's `#[doc(alias)]` attributes, leaf-check's tests and the lists in `ledger/`.\n\n",
    );
    let row = |label: &str, counts: &BTreeMap<Status, usize>| {
        let total: usize = counts.values().sum();
        let cells: Vec<String> = order
            .iter()
            .map(|s| counts.get(s).copied().unwrap_or(0).to_string())
            .collect();
        format!("| {label} | {} | {total} |\n", cells.join(" | "))
    };
    md.push_str("| Area | Ported | Ported, unchecked | Replaced | Dead | Unaccounted | Total |\n| --- | --- | --- | --- | --- | --- | --- |\n");
    md.push_str(&row("**All**", &totals));
    for (a, counts) in &by_area {
        md.push_str(&row(a, counts));
    }
    std::fs::write("docs/port-ledger.csv", csv).unwrap();
    std::fs::write("docs/port-ledger.md", md).unwrap();
    let done = totals.get(&Status::Checked).copied().unwrap_or(0)
        + totals.get(&Status::Replaced).copied().unwrap_or(0)
        + totals.get(&Status::Dead).copied().unwrap_or(0);
    println!("{done} of {} functions accounted for", functions.len());
    for p in &problems {
        eprintln!("{p}");
    }
    if check_mode && !problems.is_empty() {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::strip_comments_only;

    #[test]
    fn strip_comments_only_handles_char_literals_and_raw_strings() {
        let src = r####"
let q = '"';
let bq = b'"';
// #[doc(alias = "commented_after_char_quote")]
let raw = r#"not /* a comment */ // still string"#;
/* #[doc(alias = "block_commented")] */
#[doc(alias = "real_alias")]
fn f<'a>(s: &'a str) -> &'a str { s }
"####;
        let stripped = strip_comments_only(src);
        assert!(!stripped.contains("commented_after_char_quote"));
        assert!(!stripped.contains("block_commented"));
        assert!(stripped.contains("doc(alias = \"real_alias\")"));
        assert!(stripped.contains("not /* a comment */ // still string"));
    }
}
