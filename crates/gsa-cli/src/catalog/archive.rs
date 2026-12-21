//! Validate the complete recipe tree before creating anything in staging.
//! Neither the inspection copy nor a later cache read supplies build input.

use super::Review;
use crate::style::Role;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use tar::EntryType;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    Safe,
    Review(&'static str),
    Blocked(&'static str),
}

use Verdict::*;

struct Item {
    path: PathBuf,
    kind: EntryType,
    target: Option<PathBuf>,
    verdict: Verdict,
}

fn valid(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    !path.as_os_str().is_empty() && !path.as_os_str().as_bytes().contains(&0)
}

fn directory_syntax(path: &Path) -> bool {
    let raw = path.as_os_str().as_encoded_bytes();
    raw.ends_with(b"/") || raw.ends_with(b"/.")
}

// Resolve against archive metadata only. Never collapse ".." across a link.
fn link(
    path: &Path,
    target: &Path,
    kinds: &BTreeMap<PathBuf, EntryType>,
    links: &BTreeSet<PathBuf>,
) -> Verdict {
    if !valid(target) || target.is_absolute() {
        return Blocked("invalid or absolute link target");
    }
    let mut resolved = path.parent().unwrap().to_owned();
    let mut missing = false;
    let mut parts = target.components().peekable();
    while let Some(part) = parts.next() {
        match part {
            Component::CurDir => continue,
            Component::Normal(name) => resolved.push(name),
            Component::ParentDir if resolved.pop() => continue,
            _ => return Blocked("link escapes recipe"),
        }
        match kinds.get(&resolved) {
            Some(EntryType::Symlink) => return Blocked("link traverses another symlink"),
            Some(EntryType::Regular) if parts.peek().is_some() || directory_syntax(target) => {
                return Blocked("non-directory in link target")
            }
            // Tar writers can omit directory headers.
            None if !kinds
                .range(resolved.clone()..)
                .next()
                .is_some_and(|(name, _)| name.starts_with(&resolved)) =>
            {
                missing = true
            }
            _ => {}
        }
    }
    if path.starts_with(&resolved) {
        return Blocked("recursive link");
    }
    // A direct directory alias must not expose another link, including
    // a link back into this directory through a sibling.
    if links
        .range(resolved.clone()..)
        .next()
        .is_some_and(|name| name.starts_with(&resolved))
    {
        return Blocked("directory target contains symlinks");
    }
    if missing {
        Review("unresolved symlink")
    } else {
        Safe
    }
}

fn inspect(bytes: &[u8], required: &[&str]) -> io::Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut kinds = BTreeMap::new();
    let mut names = 0;
    for entry in tar::Archive::new(bytes).entries()? {
        let entry = entry?;
        let path = entry.path()?.into_owned();
        let kind = entry.header().entry_type();
        let target = entry.link_name()?.map(|p| p.into_owned());
        names += path.as_os_str().len() + target.as_ref().map_or(0, |p| p.as_os_str().len());
        if items.len() >= 65536
            || names > 4 * 1024 * 1024
            || path.components().count() > 128
            || target
                .as_ref()
                .is_some_and(|p| p.as_os_str().len() >= 4096 || p.components().count() > 128)
        {
            return Err(io::Error::other("recipe archive metadata limit exceeded"));
        }
        let verdict = if !valid(&path)
            || (!kind.is_dir() && directory_syntax(&path))
            || path
                .components()
                .any(|p| !matches!(p, Component::Normal(_)))
        {
            Blocked("invalid archive path")
        } else if let std::collections::btree_map::Entry::Vacant(slot) = kinds.entry(path.clone()) {
            slot.insert(kind);
            if kind.is_file() || kind.is_dir() || kind.is_symlink() {
                Safe
            } else {
                Blocked("unsupported entry type")
            }
        } else {
            Blocked("duplicate path")
        };
        items.push(Item {
            path,
            kind,
            target,
            verdict,
        });
    }
    let links = kinds
        .iter()
        .filter(|(_, kind)| kind.is_symlink())
        .map(|(path, _)| path.clone())
        .collect();
    for item in &mut items {
        if item.verdict != Safe {
            continue;
        }
        let path = &item.path;
        if path
            .ancestors()
            .skip(1)
            .any(|p| kinds.get(p).is_some_and(|k| !k.is_dir()))
        {
            item.verdict = Blocked("non-directory ancestor");
        } else if required.iter().any(|file| path == Path::new(file)) && !item.kind.is_file() {
            item.verdict = Blocked("required file must be regular");
        } else if item.kind.is_symlink() {
            item.verdict = match &item.target {
                Some(target) => link(path, target, &kinds, &links),
                None => Blocked("missing link target"),
            };
        }
    }
    for file in required {
        if !kinds.contains_key(Path::new(file)) {
            items.push(Item {
                path: file.into(),
                kind: EntryType::Regular,
                target: None,
                verdict: Blocked("missing required file"),
            });
        }
    }
    Ok(items)
}

// The files/ inspection tree contains only inert copies. Links are installed
// last in private staging, so no later archive write can traverse one.
fn extract(root: &Path, bytes: &[u8], items: &[Item], inspection: bool) -> io::Result<()> {
    fs::create_dir_all(root.parent().expect("private staging parent"))?;
    fs::create_dir(root)?;
    for (entry, item) in tar::Archive::new(bytes).entries()?.zip(items) {
        let mut entry = entry?;
        if item.verdict != Safe || item.kind.is_symlink() {
            continue;
        }
        let path = root.join(&item.path);
        if item.kind.is_dir() {
            fs::create_dir_all(path)?;
        } else {
            fs::create_dir_all(path.parent().unwrap())?;
            let exec = if inspection {
                0
            } else {
                entry.header().mode()? & 0o111
            };
            let mut output = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600 | exec)
                .open(path)?;
            io::copy(&mut entry, &mut output)?;
        }
    }
    if !inspection {
        for item in items.iter().filter(|i| i.kind.is_symlink()) {
            let path = root.join(&item.path);
            fs::create_dir_all(path.parent().unwrap())?;
            symlink(item.target.as_ref().expect("validated link"), path)?;
        }
    }
    Ok(())
}

fn tree(items: &[Item], color: bool) -> String {
    use std::fmt::Write;
    let mut ordered: Vec<_> = items.iter().collect();
    ordered.sort_by_key(|item| &item.path);
    let mut tree = String::new();
    for item in ordered {
        let mut line = format!("{:?}", item.path);
        if let Some(target) = &item.target {
            write!(line, " → {target:?}").unwrap();
        }
        let role = match item.verdict {
            Blocked(reason) => {
                write!(line, " [blocked: {reason}, {:?}]", item.kind).unwrap();
                Role::Fail
            }
            Review(reason) => {
                write!(line, " [review: {reason}]").unwrap();
                Role::DiagnosticWarning
            }
            Safe if item.kind.is_dir() => Role::Directory,
            Safe => Role::Dim,
        };
        let depth = item.path.components().count().saturating_sub(1);
        writeln!(
            tree,
            "{}├── {}",
            "│   ".repeat(depth),
            crate::style::paint_if(color, role, &line)
        )
        .unwrap();
    }
    tree
}

fn dump(bytes: &[u8], items: &[Item], label: &str, plain: &str) -> io::Result<PathBuf> {
    use std::io::Read;
    let mut nonce = [0; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    let path = PathBuf::from(format!("/tmp/gsa-review-{:x}", u128::from_le_bytes(nonce)));
    fs::DirBuilder::new().mode(0o700).create(&path)?;
    fs::write(path.join("archive.tar"), bytes)?;
    fs::write(path.join("tree.txt"), plain)?;
    let findings: Vec<_> = items
        .iter()
        .filter(|item| item.verdict != Safe)
        .map(|item| {
            serde_json::json!({
                "path": item.path.to_string_lossy(),
                "target": item.target.as_ref().map(|t| t.to_string_lossy()),
                "kind": format!("{:?}", item.kind),
                "verdict": item.verdict
            })
        })
        .collect();
    fs::write(
        path.join("findings.json"),
        serde_json::to_vec_pretty(&serde_json::json!({"recipe":label,"findings":findings}))?,
    )?;
    Ok(path)
}

pub(super) fn stage(
    root: &Path,
    bytes: &[u8],
    required: &[&str],
    label: &str,
    review: &mut Review<'_>,
) -> Result<(), String> {
    let items = inspect(bytes, required).map_err(|e| format!("invalid recipe archive: {e}"))?;
    let blocked = items
        .iter()
        .filter(|i| matches!(i.verdict, Blocked(_)))
        .count();
    let suspicious = items
        .iter()
        .filter(|i| matches!(i.verdict, Review(_)))
        .count();
    if blocked + suspicious > 0 {
        let plain = tree(&items, false);
        let dir = dump(bytes, &items, label, &plain)
            .map_err(|e| format!("cannot save archive for inspection: {e}"))?;
        let copies = extract(&dir.join("files"), bytes, &items, true);
        let title = format!("suspicious recipe archive — {label}");
        let heading = if review.human {
            use crate::output::{human_line_with_color, Line};
            let kind = if blocked > 0 {
                Line::Error
            } else {
                Line::Warning
            };
            human_line_with_color(kind, &title, review.color)
        } else {
            format!("gsa: {title}")
        };
        let page = format!(
            "\n{heading}\n\nArchive tree\n{}",
            if review.color {
                tree(&items, true)
            } else {
                plain
            }
        );
        let mut err = io::stderr().lock();
        crate::pager::display(
            &page,
            &mut err,
            review.interactive,
            std::process::Stdio::from(io::stderr()),
        )
        .map_err(|e| {
            format!(
                "archive display failed: {e} (inspection at {})",
                dir.display()
            )
        })?;
        writeln!(
            err,
            "\nInspection directory: {}\n{suspicious} suspicious, {blocked} blocked",
            dir.display()
        )
        .map_err(|e| e.to_string())?;
        copies.map_err(|e| format!("inspection file copy failed: {e}"))?;
        consent(blocked, review.interactive, || review.confirm())?;
    }
    extract(root, bytes, &items, false).map_err(|e| e.to_string())
}

fn consent(
    blocked: usize,
    interactive: bool,
    confirm: impl FnOnce() -> Result<bool, String>,
) -> Result<(), String> {
    if blocked > 0 {
        return Err("unsafe recipe archive cannot be approved".into());
    }
    if !interactive {
        return Err("recipe archive requires explicit interactive approval".into());
    }
    if !confirm()? {
        return Err("recipe archive approval declined".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(entries: &[(&str, EntryType, &str)]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for &(name, kind, target) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(0);
            header.set_mode(0o644);
            header.set_entry_type(kind);
            if !target.is_empty() {
                header.set_link_name_literal(target).unwrap();
            }
            header.set_cksum();
            tar.append_data(&mut header, name, io::empty()).unwrap();
        }
        tar.into_inner().unwrap()
    }

    #[test]
    fn archive_consent_classes() {
        let mut blocked_extractions = 0;
        for (blocked, interactive, reason) in [
            (0, true, "declined"),
            (0, false, "requires explicit interactive approval"),
            (1, true, "unsafe recipe archive"),
        ] {
            let result = consent(blocked, interactive, || {
                assert!(interactive && blocked == 0);
                Ok(false)
            })
            .map(|()| blocked_extractions += 1);
            assert!(result.unwrap_err().contains(reason), "{reason}");
        }
        assert_eq!(blocked_extractions, 0);
    }

    #[test]
    fn target_may_follow_link_without_explicit_directory_headers() {
        let bytes = archive(&[
            ("license", EntryType::Symlink, "docs/LICENSE"),
            ("docs/LICENSE", EntryType::Regular, ""),
        ]);
        assert_eq!(inspect(&bytes, &[]).unwrap()[0].verdict, Safe);
    }

    #[test]
    fn traversal_and_special_entries_are_never_reviewable() {
        use EntryType::*;
        for entries in [
            vec![("x", Symlink, "/tmp")],
            vec![("x", Symlink, "../outside")],
            vec![("x", Symlink, "y/../z"), ("y", Symlink, ".")],
            vec![("x/a", Regular, ""), ("x", Symlink, "y")],
            vec![("x", Regular, ""), ("x", Directory, "")],
            vec![("x", Link, "y")],
            vec![("x", Fifo, "")],
            vec![("x", Char, "")],
            vec![("x", Symlink, ".")],
            vec![("x", Symlink, "file/.."), ("file", Regular, "")],
        ] {
            let items = inspect(&archive(&entries), &[]).unwrap();
            assert!(
                items.iter().any(|item| matches!(item.verdict, Blocked(_))),
                "{entries:?}"
            );
        }
    }

    #[test]
    fn directory_links_cannot_form_cycles() {
        use EntryType::*;
        let bytes = archive(&[
            ("a", Directory, ""),
            ("b", Directory, ""),
            ("a/to-b", Symlink, "../b"),
            ("b/to-a", Symlink, "../a"),
        ]);
        assert!(inspect(&bytes, &[])
            .unwrap()
            .iter()
            .any(|i| matches!(i.verdict, Blocked(_))));
    }

    #[test]
    fn a_regular_target_cannot_be_used_as_a_directory() {
        let bytes = archive(&[
            ("alias", EntryType::Symlink, "LICENSE/."),
            ("LICENSE", EntryType::Regular, ""),
        ]);
        assert!(matches!(
            inspect(&bytes, &[]).unwrap()[0].verdict,
            Blocked(_)
        ));
    }

    #[test]
    fn duplicate_cannot_mask_an_unsafe_parent_in_inspection() {
        use EntryType::*;
        let bytes = archive(&[
            ("x", Regular, ""),
            ("x", Directory, ""),
            ("x/file", Regular, ""),
        ]);
        let items = inspect(&bytes, &[]).unwrap();
        assert!(items[1..].iter().all(|i| matches!(i.verdict, Blocked(_))));
    }

    #[test]
    fn archive_cannot_spoof_tree_or_replace_required_file() {
        let bytes = archive(&[("PKGBUILD", EntryType::Symlink, "dir/\n\x1b[2J")]);
        let items = inspect(&bytes, &["PKGBUILD", ".SRCINFO"]).unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| matches!(i.verdict, Blocked(_))));
        let plain = tree(&items, false);
        assert_eq!(plain.lines().count(), 2);
        assert!(!plain.contains('\x1b'));
    }
}
