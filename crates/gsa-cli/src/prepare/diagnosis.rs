use super::{sync, AnchorOutcome, RefusalClass, SyncClass, SyncOutcome, SyncReport};

/// Transient explanation for one pre-dispatch decision.
pub(crate) struct Diagnosis {
    pub subject: String,
    pub input: String,
    pub cause: String,
    pub next_action: &'static str,
}

/// Classify one sync report. `absorb` answers whether the consumer chain can
/// wait (only the query-failure path consults it — an anchoring refusal
/// always parks, fish `sync_stable_version`'s rc 99).
pub(super) fn classify_sync(
    report: &SyncReport,
    absorb: bool,
    policy: Option<&crate::catalog::RecipePolicy>,
) -> (SyncClass, Vec<String>, Option<Diagnosis>) {
    // The report's own log is the loud render — owner-labelled anchor lines,
    // integrity message, provider extras note — and is printed verbatim;
    // classification only adds its own context. Re-rendering the anchor here
    // with a guessed owner label doubled the article ("the the provider") and
    // dropped the extras note `SyncReport::log` carried.
    let mut notes: Vec<String> = report.log.clone();
    let explain = |input: String, cause: &'static str, next_action: &'static str| {
        Some(Diagnosis {
            subject: report.pkg.clone(),
            input,
            cause: cause.into(),
            next_action,
        })
    };
    // Anchor outcomes refine the pass outcome first: an anchoring deferral or
    // integrity stop stands whatever the rewrite said.
    if let Some(anchor) = &report.anchor {
        match anchor {
            AnchorOutcome::Defer { reason, .. } => {
                return (
                    SyncClass::Defer(reason.key()),
                    notes,
                    source_wait(&report.pkg, reason),
                );
            }
            AnchorOutcome::IntegrityStop { file, .. } => {
                return (
                    SyncClass::Refuse(RefusalClass::IntegrityStop),
                    notes,
                    explain(
                        file.clone(),
                        "published checksum disagreement",
                        "Investigate the published and fetched digests before retrying.",
                    ),
                );
            }
            AnchorOutcome::Refused { message, .. } => {
                push_once(&mut notes, message.clone());
                return (SyncClass::Refuse(RefusalClass::AnchorRefused), notes, None);
            }
            _ => {}
        }
    }
    match &report.outcome {
        SyncOutcome::NoChange {
            reason: sync::NoChangeReason::UnknownInRepos,
        } if let Some(policy) = policy => {
            let mapping = if policy.has_stock_mapping {
                "Arch sync databases could not find the declared stock package names."
            } else {
                "Arch sync databases could not find the output names. The recipe has no explicit stock mapping."
            };
            let names = policy.stock.join(", ");
            let input = match &policy.staged_version {
                Some(version) => format!("staged {version}; lookup {names}"),
                None => format!("lookup {names}"),
            };
            (SyncClass::Defer("upstream-unverified"), notes,
                explain(
                    input,
                    mapping,
                    "An unchanged retry will repeat this lookup. Check the enabled Arch sync databases and ask the recipe maintainer to verify stock authority. Start a fresh selection after a catalog correction. Use --no-sync to intentionally build the staged version across this selection with normal source verification.",
                ))
        }
        SyncOutcome::NoChange {
            reason: sync::NoChangeReason::PkgverFunction,
        } if policy.is_some_and(|entry| matches!(entry.mode, gsa_topo::UpdateMode::Stable)) => (
            SyncClass::Refuse(RefusalClass::SyncRefused),
            notes,
            explain(
                "PKGBUILD".into(),
                "Stable version synchronization requires a literal pkgver=.",
                "Ask the recipe maintainer to review the version declaration and update mode.",
            ),
        ),
        SyncOutcome::NoChange { .. }
        | SyncOutcome::VersionMoved { .. }
        | SyncOutcome::ReleaseMoved { .. } => {
            let rewritten = !matches!(report.outcome, SyncOutcome::NoChange { .. });
            if rewritten {
                (SyncClass::Rewritten, notes, None)
            } else {
                (SyncClass::Continue, notes, None)
            }
        }
        SyncOutcome::QueryFailed { message } => {
            push_once(&mut notes, message.clone());
            if policy.is_some() {
                (SyncClass::Defer("upstream-unverified"), notes,
                    explain(
                        "version provider".into(),
                        "The selected version provider could not verify freshness.",
                        "Check the version query diagnostics above and retry after restoring provider access.",
                    ))
            } else if absorb {
                notes.push(format!(
                    "{}: consumer chain can absorb the wait — parking this recipe (deferred)",
                    report.pkg
                ));
                notes.push(
                    "  Nothing was built or installed; dependents wait (waits-on-deferred)."
                        .to_string(),
                );
                (SyncClass::Defer("upstream-unverified"), notes, None)
            } else {
                notes.push(format!(
                    "{}: consumers cannot wait — building the committed version as-is (its freshness is unverified)",
                    report.pkg
                ));
                (SyncClass::Rewritten, notes, None)
            }
        }
        SyncOutcome::Deferred {
            reason, message, ..
        } => {
            push_once(&mut notes, message.clone());
            (
                SyncClass::Defer(reason.key()),
                notes,
                source_wait(&report.pkg, reason),
            )
        }
        SyncOutcome::Refused { message, .. } | SyncOutcome::Unsupported { message, .. } => {
            push_once(&mut notes, message.clone());
            (SyncClass::Refuse(RefusalClass::SyncRefused), notes, None)
        }
    }
}

/// A message the report's log already carries verbatim is never printed twice.
fn push_once(notes: &mut Vec<String>, message: String) {
    if !notes.iter().any(|line| line.contains(&message)) {
        notes.push(message);
    }
}

fn source_wait(subject: &str, reason: &sync::DeferReason) -> Option<Diagnosis> {
    let (cause, next_action) = match reason {
        sync::DeferReason::SourceUnfetchable => (
            "Source or mirror evidence is unavailable.",
            "Resolve the source or mirror problem in the preparation notes, then retry.",
        ),
        _ => (
            "Preparation could not establish an anchor for the staged rewrite.",
            "Restore the tool or published source evidence named in the preparation notes, then retry.",
        ),
    };
    Some(Diagnosis {
        subject: subject.into(),
        input: reason.key().into(),
        cause: cause.into(),
        next_action,
    })
}

pub(super) fn freshness(subject: &str, detail: String) -> Diagnosis {
    Diagnosis {
        subject: subject.into(),
        input: "--skip".into(),
        cause: detail,
        next_action: "",
    }
}
