//! Track the accepted Git history without checking out package contents.
use super::*;
use std::os::fd::AsRawFd;

const REMOTE: &str = "https://github.com/ZhangDM-520/gsa-recipe.git";
const ACCEPTED: &str = "refs/gsa/accepted";

struct Repository(PathBuf);

impl Repository {
    fn command(&self) -> Command {
        let mut git = Command::new("git");
        git.env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_COUNT", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .arg("--git-dir")
            .arg(&self.0);
        git
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        self.run(args, -1)?.ok_or("unexpected Git status".into())
    }

    fn run(&self, args: &[&str], negative: i32) -> Result<Option<String>, String> {
        let output = self
            .command()
            .args(args)
            .output()
            .map_err(|e| e.to_string())?;
        if output.status.code() == Some(negative) {
            return Ok(None);
        }
        if !output.status.success() {
            return Err(format!(
                "recipe catalog git {} failed: {}",
                args[0],
                String::from_utf8_lossy(&output.stderr)
                    .trim()
                    .escape_debug()
            ));
        }
        Ok(Some(
            String::from_utf8(output.stdout)
                .map_err(|_| "invalid Git output")?
                .trim_end()
                .to_owned(),
        ))
    }

    fn check_trees(&self, head: &str, catalog: &Catalog) -> Result<(), String> {
        let listing = self.git(&["ls-tree", "-z", &format!("{head}:packages")])?;
        let mut trees = BTreeMap::new();
        for item in listing.split_terminator('\0') {
            let (info, id) = item.split_once('\t').ok_or("invalid package tree")?;
            let tree = info
                .strip_prefix("040000 tree ")
                .ok_or("unexpected file in packages directory")?;
            trees.insert(id, tree);
        }
        for entry in &catalog.recipes {
            let id = entry.metadata.id.as_str();
            let actual = trees.remove(id).unwrap_or("missing");
            let expected = entry.source_tree.as_deref().unwrap_or("unrecorded");
            if actual != expected || !crate::external::valid_commit(actual) {
                return Err(format!("{id}: stale recipe catalog at {head}: source tree {actual}, manifest tree {:?}. Regenerate and publish the catalog upstream. Clearing the cache cannot fix this.",expected));
            }
        }
        if let Some(id) = trees.keys().next() {
            return Err(format!("{id:?}: missing from recipe catalog at {head}. Regenerate and publish the catalog upstream."));
        }
        Ok(())
    }

    fn check_shared(&self, head: &str, catalog: &Catalog) -> Result<(), String> {
        let mut args = vec!["ls-tree", "-z", head, "--"];
        args.extend(SHARED_FILES);
        let listing = self.git(&args)?;
        let mut files = tree_files(&listing)?;
        for (name, content) in &catalog.shared {
            if !matches!(files.remove(name.as_str()),Some(("100644"|"100755",oid)) if oid==blob_id(content.as_bytes()))
            {
                return Err(format!(
                    "stale shared policy {name:?} at {head}. Republish the catalog."
                ));
            }
        }
        if let Some(name) = files.keys().next() {
            return Err(format!("stale shared policy: {name:?} missing from manifest at {head}. Republish the catalog."));
        }
        Ok(())
    }
}

// Git object identity only. Bundle integrity remains SHA-256.
fn blob_id(bytes: &[u8]) -> String {
    let mut hash = sha1::Sha1::new();
    hash.update(format!("blob {}\0", bytes.len()));
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

fn tree_files(listing: &str) -> Result<BTreeMap<&str, (&str, &str)>, String> {
    listing
        .split_terminator('\0')
        .map(|item| {
            let (info, name) = item.split_once('\t').ok_or("invalid source tree")?;
            let (mode, oid) = info
                .split_once(" blob ")
                .ok_or("unexpected non-file in source tree")?;
            Ok((name, (mode, oid)))
        })
        .collect()
}

pub(super) fn refresh(url: &str, path: &Path) -> Result<Vec<u8>, String> {
    if url != gsa_model::config::DEFAULT_RECIPE_MANIFEST_URL {
        let bytes = fetch_manifest(url, "30").map_err(|error| format!(
            "cannot refresh recipe catalog: {error}; refusing to select recipes from an unverified cache",
        ))?;
        validate(&bytes)?;
        return Ok(bytes);
    }
    fs::create_dir_all(path.parent().expect("cache parent")).map_err(|e| e.to_string())?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path.with_extension("lock"))
        .map_err(|e| e.to_string())?;
    if !lock.metadata().map_err(|e| e.to_string())?.is_file()
        || unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0
    {
        return Err("cannot lock recipe publication history".into());
    }
    let repo = Repository(path.with_extension("git"));
    if !repo.0.join("HEAD").is_file() {
        repo.git(&["init", "--bare", "--quiet"])?;
    }
    let previous = repo
        .run(&["show-ref", "--exists", ACCEPTED], 2)
        .and_then(|exists| {
            exists
                .map(|_| repo.git(&["rev-parse", "--verify", &format!("{ACCEPTED}^{{commit}}")]))
                .transpose()
        })
        .map_err(|e| format!("invalid accepted history: {e}"))?;
    let mut fetch = vec!["fetch", "--quiet", "--no-tags", "--filter=blob:none"];
    if previous.is_none() {
        fetch.push("--depth=1");
    }
    fetch.extend(["--", REMOTE, "refs/heads/main"]);
    repo.git(&fetch)?;
    let head = repo.git(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"])?;
    if !crate::external::valid_commit(&head) {
        return Err("invalid recipe publication head".into());
    }
    if let Some(previous) = &previous {
        if previous != &head
            && repo
                .run(&["merge-base", "--is-ancestor", previous, &head], 1)?
                .is_none()
        {
            return Err(format!("recipe publication rollback or history rewrite: accepted {previous}, remote {head}. Verify the upstream history before retrying."));
        }
    }
    let expected = repo.git(&["rev-parse", &format!("{head}:manifest.json")])?;
    let cached = previous
        .filter(|accepted| accepted == &head)
        .and_then(|_| read_cache(path))
        .map(|(bytes, _)| bytes)
        .filter(|bytes| blob_id(bytes) == expected);
    let bytes = match cached {
        Some(bytes) => bytes,
        None => {
            let immutable = url.replace("/main/", &format!("/{head}/"));
            let bytes = fetch_manifest(&immutable, "30")
                .map_err(|error| format!("cannot refresh recipe manifest at {head}: {error}"))?;
            if blob_id(&bytes) != expected {
                return Err(format!(
                    "downloaded recipe manifest does not match Git commit {head}"
                ));
            }
            bytes
        }
    };
    let catalog = validate(&bytes)?;
    repo.check_trees(&head, &catalog)?;
    repo.check_shared(&head, &catalog)?;
    repo.git(&["update-ref", ACCEPTED, &head])?;
    Ok(bytes)
}

/// Compare all staged files, including the publisher's regular copies of Git links.
pub(super) fn verify_files(
    publication: &Publication,
    entry: &Entry,
    path: &Path,
) -> Result<(), String> {
    if publication.url != gsa_model::config::DEFAULT_RECIPE_MANIFEST_URL {
        return Ok(());
    }
    let Some(tree) = entry.source_tree.as_deref() else {
        // A replay pinned before source-tree publication.
        if std::env::var_os("GSA_RECIPE_CATALOG_SHA256").is_some() {
            return Ok(());
        }
        return Err("missing published recipe tree".into());
    };
    if !crate::external::valid_commit(tree) {
        return Err("invalid published recipe tree".into());
    }
    let repo = Repository(
        cache_path(&publication.url)
            .ok_or("missing catalog cache")?
            .with_extension("git"),
    );
    let listing = repo.git(&["ls-tree", "-rz", tree])?;
    let mut files = tree_files(&listing)?;
    for (name, target) in &entry.source_links {
        if files.get(name.as_str()) != Some(&("120000", blob_id(target.as_bytes()).as_str())) {
            return Err(format!("incorrect source link {name:?}"));
        }
        let mut resolved = PathBuf::from(name);
        resolved.pop();
        for part in Path::new(target).components() {
            match part {
                std::path::Component::Normal(p) => resolved.push(p),
                std::path::Component::ParentDir if resolved.pop() => (),
                std::path::Component::CurDir => (),
                _ => return Err("invalid source link target".into()),
            }
        }
        let target = resolved.to_str().ok_or("invalid link path")?;
        let expected = files
            .get(target)
            .copied()
            .filter(|(mode, _)| *mode != "120000" && !entry.source_links.contains_key(target))
            .ok_or("source link must target a regular file")?;
        *files.get_mut(name.as_str()).expect("validated link") = expected;
    }
    let mut pending = vec![path.to_owned()];
    while let Some(dir) = pending.pop() {
        for item in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let item = item.map_err(|e| e.to_string())?;
            let kind = item.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                pending.push(item.path());
                continue;
            }
            let file = item.path();
            let name = file
                .strip_prefix(path)
                .expect("staged child")
                .to_str()
                .ok_or("invalid staged path")?;
            if !kind.is_file() {
                return Err(format!("unexpected link in published bundle {name:?}"));
            }
            use std::os::unix::fs::PermissionsExt;
            let mode = if item
                .metadata()
                .map_err(|e| e.to_string())?
                .permissions()
                .mode()
                & 0o100
                != 0
            {
                "100755"
            } else {
                "100644"
            };
            let bytes = fs::read(file.as_path()).map_err(|e| e.to_string())?;
            if files.remove(name) != Some((mode, blob_id(&bytes).as_str())) {
                return Err(format!(
                    "{} differs from source tree {tree}. Republish the matching bundle.",
                    name.escape_debug()
                ));
            }
        }
    }
    if let Some(name) = files.keys().next() {
        return Err(format!(
            "{name:?} missing from bundle for source tree {tree}"
        ));
    }
    Ok(())
}
