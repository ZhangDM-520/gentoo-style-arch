//! Shell completion (contract §D.1): the `--complete` answer and the
//! `--print-completion` wrappers.
//!
//! The grammar lives in `args` (`FLAGS`, `ACTIONS`, `Family`), the names live
//! in the topology, local DB and binpkg index. This module only maps a position to candidates. The
//! three wrapper texts are constants here for the same reason the makepkg
//! bodies are: a shipped file that restates the grammar could drift from the
//! binary, so the wrapper asks the binary instead.
//!
//! Protocol (the wrappers depend on every clause):
//!
//! * argv after `gsa`; the LAST word is the partial token and may be empty;
//! * stdout: `value<TAB>description` per candidate, or the single line
//!   `#mode files` to hand a path position back to the shell;
//! * rc 0 always, and silence on every failure — completion is advisory, so
//!   the fail-closed read discipline (rule 71) deliberately does not apply:
//!   nothing here decides anything. See `docs/gsa-contract.md` §D.1.

use crate::output::{legacy, Line};
use std::io::Write;

use crate::args::{flag_spec, parse, Family, ACTIONS, FLAGS};

/// One completion position's answer.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Values(Vec<(String, String)>),
    /// A path position: the shell completes a file, not a word from us.
    Files,
}

/// The names completion needs, loaded only when the position asks for them
/// (a flag or a family answer costs no store read).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Names {
    pub ids: Vec<String>,
    pub sets: Vec<String>,
}

/// The families, in contract order, with their `--help` one-liners.
fn families() -> Vec<(String, String)> {
    let described = |family: Family| match family {
        Family::Q => "query the installed database and the side-car",
        Family::S => "build + install the selection",
        Family::B => "build only: archives to the build cache",
        Family::U => "install from archives: nothing is built",
        Family::M => "maintain engine state",
    };
    Family::ALL
        .into_iter()
        .map(|family| (family.as_str().to_string(), described(family).to_string()))
        .chain([
            ("fetch".to_string(), "exactly gsa -Sw".to_string()),
            ("--help".to_string(), "the spelling roster".to_string()),
        ])
        .collect()
}

/// The first family named by the words (a cluster may carry letters).
fn family_in(words: &[String]) -> Option<Family> {
    for word in words {
        if word == "fetch" {
            return Some(Family::S);
        }
        if let Some(rest) = word.strip_prefix('-') {
            if let Some(family) = rest
                .chars()
                .next()
                .and_then(|c| Family::ALL.into_iter().find(|f| f.letter() == c))
            {
                return Some(family);
            }
        }
    }
    None
}

/// The action letter a family cluster carries (`-Qp` -> 'p'), if any.
fn action_in(words: &[String]) -> Option<char> {
    for word in words {
        if let Some(rest) = word.strip_prefix('-') {
            let mut letters = rest.chars();
            if let Some(first) = letters.next() {
                if Family::ALL.iter().any(|family| family.letter() == first) {
                    return letters.next();
                }
            }
        }
    }
    None
}

/// A flag's value position: the choices the engine will itself accept,
/// read from the vocabulary that owns them (`Toolchain::ALL`,
/// `gsa_topo::INTENSITY_LEVELS`) rather than restated here.
fn value_answer(name: &str, partial: &str) -> Answer {
    match name {
        "toolchain" => Answer::Values(
            gsa_model::toolchain::Toolchain::ALL
                .into_iter()
                .map(|toolchain| toolchain.as_str())
                .filter(|value| value.starts_with(partial))
                .map(|value| (value.to_string(), format!("the {value} makepkg body")))
                .collect(),
        ),
        "intensity" => Answer::Values(
            gsa_topo::INTENSITY_LEVELS
                .into_iter()
                .filter(|value| value.starts_with(partial))
                .map(|value| (value.to_string(), String::new()))
                .collect(),
        ),
        // `auto` is the only derived answer; a value the operator has already
        // typed stays a candidate so TAB never takes it away.
        "lanes" | "jobs" => {
            let mut out: Vec<(String, String)> = Vec::new();
            if "auto".starts_with(partial) {
                out.push(("auto".to_string(), "derive from the CPU budget".to_string()));
            }
            if !partial.is_empty()
                && partial != "auto"
                && partial.chars().all(|c| c.is_ascii_digit())
            {
                out.push((partial.to_string(), "keep the current value".to_string()));
            }
            Answer::Values(out)
        }
        "state-dir" | "build-dir" | "config" => Answer::Files,
        // Numeric or free-form: the operator types it, and inventing a value
        // would suggest something the engine has not agreed to.
        _ => Answer::Values(Vec::new()),
    }
}

/// Extend the first token in place. The parser checks modifier combinations,
/// while the action roster supplies the descriptions for a bare family.
fn cluster_extensions(family: Family, partial: &str) -> Vec<(String, String)> {
    let suffix = &partial[family.as_str().len()..];
    let mut out = Vec::new();

    if suffix.is_empty() {
        out.extend(
            ACTIONS
                .iter()
                .filter(|action| {
                    action.family == family
                        && !(family == Family::S && matches!(action.letter, 'i' | 's' | 'g'))
                })
                .map(|action| {
                    (
                        format!("{partial}{}", action.letter),
                        action.description.to_string(),
                    )
                }),
        );
    }
    match (family, suffix) {
        (Family::S, "" | "y") => out.push((
            "-Syu".to_string(),
            "refresh and upgrade Arch, then check GSA rebuilds (catalog mode)".to_string(),
        )),
        (Family::M, "c") => out.push((
            "-Mcc".to_string(),
            "prune all workspace archives and their VCS sidecars".to_string(),
        )),
        (Family::M, "cc") => out.push((
            "-Mccc".to_string(),
            "also prune downloaded sources".to_string(),
        )),
        _ => {}
    }
    if family
        .modifiers()
        .chars()
        .any(|letter| suffix.matches(letter).count() > 1)
    {
        return out;
    }
    for letter in family.modifiers().chars().filter(|c| !suffix.contains(*c)) {
        let candidate = format!("{partial}{letter}");
        if parse(std::slice::from_ref(&candidate)).is_ok() {
            let description = match (family, letter) {
                (Family::U, 'a') => "install all complete indexed archives in one transaction",
                (_, 'f') => "force install, bypassing the already-current check",
                (_, 'c') => "prune build trees and archives before building",
                _ => continue,
            };
            out.push((candidate, description.to_string()));
        }
    }
    out
}

/// Query hints use pacman's displayed versions or the last retained
/// registration per recipe. An installed name wins a catalog collision.
fn query_packages(
    inv: &crate::args::Invocation,
    partial: &str,
    names: impl FnOnce() -> Names,
) -> Answer {
    let mut versions = if inv.action == Some('b') {
        crate::query::binpkg_index(inv)
            .into_iter()
            .flat_map(|index| index.rows)
            .map(|row| (row.recipe_id, row.version))
            .collect()
    } else {
        let conf = inv.config.as_deref().map(std::path::Path::new);
        gsa_install::pacman_db_root_for(conf)
            .map(|root| gsa_install::localdb::installed_versions(&root))
            .unwrap_or_default()
    };
    if inv.action == Some('i') {
        for id in names().ids {
            versions.entry(id).or_default();
        }
    }
    Answer::Values(
        versions
            .into_iter()
            .filter(|(name, _)| name.starts_with(partial) && !name.starts_with('-'))
            .collect(),
    )
}

/// The answer for one position.
///
/// `names` is a closure so a flag position never pays for a store read.
pub fn answer(words: &[String], names: impl FnOnce() -> Names) -> Answer {
    let partial = words.last().map(String::as_str).unwrap_or("");
    let preceding = if words.is_empty() {
        &words[..0]
    } else {
        &words[..words.len() - 1]
    };

    if preceding.len() == 1
        && preceding[0] == "-M"
        && crate::args::EXPORT_BUILD_HISTORY_FLAG.starts_with(partial)
    {
        return Answer::Values(vec![(
            crate::args::EXPORT_BUILD_HISTORY_FLAG.into(),
            crate::args::EXPORT_BUILD_HISTORY_DESCRIPTION.into(),
        )]);
    }

    // Everything after `--` belongs to pacman: a path, never a word of ours.
    if preceding.iter().any(|word| word == "--") {
        return Answer::Files;
    }

    // A value position: the previous word is a flag that takes one.
    if let Some(previous) = preceding.last() {
        if !previous.contains('=') {
            if let Some(name) = previous.strip_prefix("--") {
                if let Some(spec) = flag_spec(name) {
                    if spec.takes_value {
                        return value_answer(spec.name, partial);
                    }
                }
            }
        }
    }

    if preceding.is_empty() {
        if let Some(family) = Family::ALL
            .into_iter()
            .find(|f| partial.starts_with(f.as_str()))
        {
            return Answer::Values(cluster_extensions(family, partial));
        }
        return Answer::Values(
            families()
                .into_iter()
                .filter(|(value, _)| value.starts_with(partial))
                .collect(),
        );
    }

    let family = family_in(preceding);
    let action = action_in(preceding);
    if family == Some(Family::S) && action == Some('y') {
        return Answer::Values(
            [("--config", "target pacman configuration")]
                .into_iter()
                .filter(|(flag, _)| partial.starts_with('-') && flag.starts_with(partial))
                .map(|(flag, description)| (flag.into(), description.into()))
                .collect(),
        );
    }

    // `-Qp <archive…>` and `-Qo <path…>` are filesystem positions (§B.3,
    // §D.1): the shell owns them, so never offer recipe ids or group names —
    // a filename may legally begin with `@`, so this has to precede the
    // group branch.
    if family == Some(Family::Q) && matches!(action, Some('p' | 'o')) {
        return Answer::Files;
    }

    let groups = family == Some(Family::Q) && action == Some('g');
    if family == Some(Family::Q) && !partial.starts_with('-') {
        match action {
            Some('a' | 'g') => {}
            Some('i') if partial.starts_with('@') => {}
            Some('i' | 'l' | 's' | 'd' | 'b') => {
                let Ok(crate::args::Parsed::Invoke(inv)) = parse(preceding) else {
                    return Answer::Values(Vec::new());
                };
                return query_packages(&inv, partial, names);
            }
            _ => return Answer::Values(Vec::new()),
        }
    }

    if partial.starts_with('@') || (groups && !partial.starts_with('-')) {
        let prefix = if partial.starts_with('@') { "@" } else { "" };
        let mut out = std::collections::BTreeMap::new();
        for group in gsa_model::Group::ROSTER {
            out.insert(format!("{prefix}{group}"), format!("group {group}"));
        }
        let mut sets = names().sets;
        if !groups {
            sets.extend(
                crate::select::load_user_sets_at(None)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(name, _)| name),
            );
        }
        for set in sets {
            out.entry(format!("{prefix}{set}"))
                .or_insert_with(|| format!("set {set}"));
        }
        return Answer::Values(
            out.into_iter()
                .filter(|(name, _)| name.starts_with(partial))
                .collect(),
        );
    }

    // `--toolchain=gc`: the value rides in the same token as the flag, so a
    // candidate has to spell the whole token back.
    if let Some(rest) = partial.strip_prefix("--") {
        if let Some((name, value)) = rest.split_once('=') {
            if let Some(spec) = flag_spec(name) {
                if spec.takes_value && family.is_none_or(|f| spec.applies_to(f)) {
                    return match value_answer(spec.name, value) {
                        Answer::Values(list) => Answer::Values(
                            list.into_iter()
                                .map(|(candidate, description)| {
                                    (format!("--{name}={candidate}"), description)
                                })
                                .collect(),
                        ),
                        Answer::Files => Answer::Files,
                    };
                }
            }
        }
    }

    if partial.starts_with('-') {
        let mut out: Vec<(String, String)> = Vec::new();
        out.extend(
            FLAGS
                .iter()
                .filter(|spec| family.is_none_or(|f| spec.applies_to(f)))
                .filter(|spec| spec.name != "refresh-ownership" || action == Some('d'))
                .map(|spec| (format!("--{}", spec.name), spec.description.to_string())),
        );
        if matches!(
            (family, action),
            (Some(Family::M), Some('d' | 'i')) | (Some(Family::Q), Some('d'))
        ) {
            out.push(("--config".into(), "target pacman configuration".into()));
        }
        out.push((
            "--".to_string(),
            "forward the rest to pacman verbatim".to_string(),
        ));
        out.retain(|(value, _)| value.starts_with(partial));
        return Answer::Values(out);
    }

    // `-U` takes archives as well as refs: a path-looking word is the shell's.
    if family == Some(Family::U) && partial.contains('/') {
        return Answer::Files;
    }

    Answer::Values(
        names()
            .ids
            .into_iter()
            .filter(|id| id.starts_with(partial))
            .map(|id| (id, String::new()))
            .collect(),
    )
}

/// The `--complete` seam: print the answer, always with rc 0.
pub fn run(words: &[String], out: &mut dyn Write) -> i32 {
    match answer(words, load_names) {
        Answer::Files => {
            let _ = writeln!(out, "#mode files");
        }
        Answer::Values(candidates) => {
            for (value, description) in candidates {
                // A corrupt record must never inject a second field or candidate.
                if value
                    .chars()
                    .chain(description.chars())
                    .any(char::is_control)
                {
                    continue;
                }
                if description.is_empty() {
                    let _ = writeln!(out, "{value}");
                } else {
                    let _ = writeln!(out, "{value}\t{description}");
                }
            }
        }
    }
    0
}

/// The names completion offers, or empty: an unreadable workspace must not
/// turn a TAB into a diagnostic.
fn load_names() -> Names {
    let mut names = Names::default();
    if let Some(url) = crate::catalog::manifest_url().ok().flatten() {
        if let Some(catalog) = crate::catalog::for_completion(&url) {
            for entry in catalog.recipes.into_iter().map(|entry| entry.metadata) {
                names.ids.push(entry.id);
                names.ids.extend(entry.srcinfo.outputs.into_keys());
                names.sets.extend(entry.groups);
            }
        }
    } else if let Some(root) = crate::resolve_root_readonly() {
        if let Ok(project) = crate::load_project(&root) {
            for record in &project.topology.records {
                names.ids.push(record.id.as_str().to_string());
            }
            for set in &project.sets {
                names.sets.push(set.name.clone());
            }
        }
    }
    names.ids.sort();
    names.ids.dedup();
    names.sets.sort();
    names.sets.dedup();
    names
}

const FISH_WRAPPER: &str = r#"# gsa completion for fish — generated by `gsa --print-completion fish`.
# The grammar is the binary's: this file only forwards the command line.
function __gsa_complete_names
    set -l words (commandline -opc)
    set -e words[1]
    set -l token "$(commandline -ct)"
    set -l answer (gsa --complete $words "$token" 2>/dev/null)
    if contains -- '#mode files' $answer
        # Leave Fish's native file completion enabled.
        return 1
    end
    set -g __gsa_completion_answers $answer
end

function __gsa_print_names
    if set -q __gsa_completion_answers[1]
        printf '%s\n' $__gsa_completion_answers
    end
    set -eg __gsa_completion_answers
end

# The condition and candidate expansion share one engine response.
complete -c gsa -f -n '__gsa_complete_names' -a '(__gsa_print_names)'
"#;

const BASH_WRAPPER: &str = r#"# gsa completion for bash — generated by `gsa --print-completion bash`.
# The grammar is the binary's: this function only forwards the command line.
_gsa() {
    local out line
    out=$(gsa --complete "${COMP_WORDS[@]:1:COMP_CWORD}" 2>/dev/null)
    if [ "$out" = '#mode files' ]; then
        COMPREPLY=()
        compopt -o default 2>/dev/null
        return
    fi
    COMPREPLY=()
    while IFS= read -r line; do
        [ -z "$line" ] && continue
        COMPREPLY+=("${line%%$'\t'*}")
    done <<< "$out"
    compopt -o nospace 2>/dev/null
}
complete -F _gsa gsa
"#;

const ZSH_WRAPPER: &str = r#"#compdef gsa
# gsa completion for zsh — generated by `gsa --print-completion zsh`.
# The grammar is the binary's: this file only forwards the command line.
# Installed as site-functions/_gsa, so compinit autoloads this body as the
# `_gsa` completion function: no `_gsa() { … }` wrapper, and `typeset` rather
# than `local` so the body is also valid when sourced directly.
typeset -a _gsa_candidates _gsa_descriptions
_gsa_out=$(gsa --complete "${(@)words[2,CURRENT]}" 2>/dev/null)
if [[ $_gsa_out == '#mode files' ]]; then
    _files
    return
fi
for _gsa_line in ${(f)_gsa_out}; do
    [[ -z $_gsa_line ]] && continue
    _gsa_candidates+=("${_gsa_line%%$'\t'*}")
    if [[ $_gsa_line == *$'\t'* ]]; then
        _gsa_descriptions+=("${_gsa_candidates[-1]} (${_gsa_line#*$'\t'})")
    else
        _gsa_descriptions+=("${_gsa_line%%$'\t'*}")
    fi
done
(( ${#_gsa_candidates} )) || return 1
compadd -d _gsa_descriptions -- "${_gsa_candidates[@]}"
"#;

/// The `--print-completion` seam: one wrapper's text, or a usage error naming
/// the three it accepts.
pub fn print_wrapper(shell: &str, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let text = match shell {
        "fish" => FISH_WRAPPER,
        "bash" => BASH_WRAPPER,
        "zsh" => ZSH_WRAPPER,
        "" => {
            let _ = writeln!(
                err,
                "{}",
                legacy(
                    Line::Error,
                    "gsa: ",
                    "--print-completion: missing shell (fish|bash|zsh)"
                )
            );
            return crate::RC_USAGE;
        }
        other => {
            let _ = writeln!(
                err,
                "{}",
                legacy(
                    Line::Error,
                    "gsa: ",
                    format!("--print-completion: unknown shell '{other}' (fish|bash|zsh)")
                )
            );
            return crate::RC_USAGE;
        }
    };
    let _ = write!(out, "{text}");
    0
}

impl Family {
    /// The uppercase letter that opens a cluster: `as_str()` is `-S`, so the
    /// letter is its second character — one spelling, not a fifth match.
    fn letter(self) -> char {
        self.as_str().chars().nth(1).unwrap_or('?')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn no_names() -> Names {
        panic!("this position must not read the workspace")
    }

    fn values(answer: Answer) -> Vec<(String, String)> {
        match answer {
            Answer::Values(list) => list,
            other => panic!("expected values, got {other:?}"),
        }
    }

    fn offered(answer: Answer) -> Vec<String> {
        values(answer).into_iter().map(|(value, _)| value).collect()
    }

    #[test]
    fn the_first_word_offers_the_families() {
        // An empty argv is the position before `gsa`'s name: the wrapper
        // calls the seam with no words and must get every family back.
        assert_eq!(
            offered(answer(&[], no_names)),
            vec!["-Q", "-S", "-B", "-U", "-M", "fetch", "--help"]
        );
        // A prefix narrows without a store read.
        assert_eq!(
            offered(answer(&words(&["-"]), no_names)),
            vec!["-Q", "-S", "-B", "-U", "-M", "--help"]
        );
    }

    #[test]
    fn a_family_offers_its_clusters_and_its_documented_flags() {
        let clusters = offered(answer(&words(&["-S"]), no_names));
        let list = values(answer(&words(&["-S", "-"]), no_names));
        let spellings: Vec<&str> = list.iter().map(|(value, _)| value.as_str()).collect();
        assert!(
            clusters.contains(&"-Sl".to_string()),
            "the selection listing letter"
        );
        assert!(
            clusters.contains(&"-Syu".to_string()),
            "the one two-letter action"
        );
        assert!(spellings.contains(&"--dry-run"), "the roster flags");
        assert!(spellings.contains(&"--toolchain"));
        // Clusters are family-scoped: a -Q letter is not offered on -S.
        assert!(!clusters.contains(&"-Qt".to_string()));
        assert!(spellings.iter().all(|flag| flag.starts_with("--")));
        // So are the flags: a maintainer-only modifier is not suggested on a
        // build run, and a build knob is not suggested on a query.
        assert!(!spellings.contains(&"--tail") && !spellings.contains(&"--keep"));
        let query = offered(answer(&words(&["-Q", "-"]), no_names));
        assert!(query.contains(&"--machine".to_string()));
        assert!(
            !query.contains(&"--toolchain".to_string())
                && !query.contains(&"--dry-run".to_string()),
            "a -Q query must not be offered build-run flags: {query:?}"
        );
        assert!(
            list.iter().all(|(_, description)| !description.is_empty()),
            "every candidate in this position carries menu text"
        );
    }

    #[test]
    fn a_value_position_offers_what_the_engine_will_accept() {
        assert_eq!(
            offered(answer(&words(&["-B", "--toolchain", ""]), no_names)),
            vec!["gcc", "clang"]
        );
        // `auto` is a lanes/jobs answer, never an intensity profile: the
        // budget resolver rejects it (gsa-sched/src/budget.rs), so completing
        // it would hand the operator a usage error.
        assert_eq!(
            offered(answer(&words(&["-B", "--intensity", ""]), no_names)),
            gsa_topo::INTENSITY_LEVELS.to_vec()
        );
        assert_eq!(
            offered(answer(&words(&["-B", "--lanes", ""]), no_names)),
            vec!["auto"]
        );
        // A value the operator already typed stays a candidate.
        assert_eq!(
            offered(answer(&words(&["-B", "--lanes", "8"]), no_names)),
            vec!["8"]
        );
        // A free-form value claims nothing rather than guessing.
        assert!(offered(answer(&words(&["-Ml", "--tail", ""]), no_names)).is_empty());
    }

    #[test]
    fn the_namespace_offers_groups_then_sets() {
        let names = Names {
            ids: vec!["zlib-ng-git".to_string()],
            sets: vec!["desktop".to_string()],
        };
        let list = offered(answer(&words(&["-S", "@"]), || names));
        assert!(list.contains(&"@core".to_string()));
        assert!(list.contains(&"@build-tools".to_string()));
        assert!(list.contains(&"@desktop".to_string()));
        assert!(
            !list.contains(&"zlib-ng-git".to_string()),
            "@ is the namespace, not the roster"
        );
    }

    #[test]
    fn a_trailing_dash_dash_hands_the_rest_to_the_shell() {
        assert_eq!(
            answer(&words(&["-U", "--", "a.pkg"]), no_names),
            Answer::Files
        );
        assert_eq!(answer(&words(&["-Ua", "--", ""]), no_names), Answer::Files);
    }

    #[test]
    fn query_path_positions_are_the_shells_business() {
        for action in ["-Qp", "-Qo"] {
            assert_eq!(
                answer(&words(&[action, "/et"]), no_names),
                Answer::Files,
                "{action} did not hand its path to the shell"
            );
            assert_eq!(
                answer(&words(&[action, ""]), no_names),
                Answer::Files,
                "{action} offered names instead of files"
            );
            // A filename may begin with `@`: the path branch must precede
            // group completion.
            assert_eq!(
                answer(&words(&[action, "@/tmp"]), no_names),
                Answer::Files,
                "{action} offered groups for a path"
            );
        }
    }

    #[test]
    fn an_archive_path_is_the_shells_business() {
        assert_eq!(
            answer(&words(&["-U", "/var/cache/pkg/"]), no_names),
            Answer::Files
        );
        // A bare ref stays ours.
        let names = Names {
            ids: vec!["mesa-git".to_string()],
            sets: Vec::new(),
        };
        assert_eq!(
            offered(answer(&words(&["-U", "mesa"]), || names)),
            vec!["mesa-git"]
        );
        // A path-valued flag is the shell's too.
        assert_eq!(
            answer(&words(&["-S", "--state-dir", "/v"]), no_names),
            Answer::Files
        );
    }

    #[test]
    fn an_inline_value_completes_the_whole_token() {
        // `--toolchain=gc` is one token: the answer has to spell it back, or
        // the shell replaces the flag with a bare value.
        assert_eq!(
            offered(answer(&words(&["-B", "--toolchain=gc"]), no_names)),
            vec!["--toolchain=gcc"]
        );
        // The same family mask applies to the inline form.
        assert!(offered(answer(&words(&["-Q", "--toolchain=gc"]), no_names)).is_empty());
    }

    #[test]
    fn query_positions_use_their_own_namespace() {
        for action in ["-Q", "-Qu", "-Qr", "-Qt"] {
            for partial in ["", "@"] {
                assert!(offered(answer(&words(&[action, partial]), || panic!(
                    "unexpected lookup"
                )))
                .is_empty());
            }
        }
        for prefix in ["desk", "@desk"] {
            let group = answer(&words(&["-Qg", prefix]), || Names {
                ids: vec!["desk-app".into()],
                sets: vec!["desktop".into()],
            });
            assert_eq!(offered(group), vec![format!("{prefix}top")]);
        }
    }

    #[test]
    fn abi_uses_recipe_names() {
        let names = Names {
            ids: vec!["zlib-ng-git".to_string(), "zstd".to_string()],
            sets: Vec::new(),
        };
        assert_eq!(
            offered(answer(&words(&["-Qa", "z"]), || names)),
            vec!["zlib-ng-git", "zstd"]
        );
        // A family letter the grammar does not have cannot panic a TAB.
        assert!(offered(answer(&words(&["-Z", "-"]), no_names)).contains(&"--dry-run".to_string()));
    }

    #[test]
    fn descriptions_never_break_the_candidate_line() {
        // The wire is one line per candidate; a tab or a newline in the
        // description would corrupt every wrapper's parse.
        let words_list = words(&["-S", "-"]);
        for (value, description) in values(answer(&words_list, no_names)) {
            assert!(!value.contains('\t') && !value.contains('\n'), "{value}");
            assert!(
                !description.contains('\t') && !description.contains('\n'),
                "{value}: {description}"
            );
        }
    }

    #[test]
    fn the_wrappers_are_grammar_free() {
        // Each wrapper must ask the binary: a static list would be the second
        // grammar the roster rule forbids.
        for wrapper in [FISH_WRAPPER, BASH_WRAPPER, ZSH_WRAPPER] {
            assert!(wrapper.contains("gsa --complete"), "{wrapper}");
            assert!(
                !wrapper.contains("--dry-run") && !wrapper.contains("@core"),
                "a wrapper restates the grammar: {wrapper}"
            );
        }
    }

    #[test]
    fn completion_omits_retired_s_query_clusters() {
        let spellings = offered(answer(&words(&["-S"]), no_names));
        for retired in ["-Si", "-Ss", "-Sg"] {
            assert!(
                !spellings.contains(&retired.to_string()),
                "retired cluster {retired} leaked into completion: {spellings:?}"
            );
        }
    }
}
