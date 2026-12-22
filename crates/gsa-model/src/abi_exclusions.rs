//! Documented Tier-2 ABI exceptions shared by the topology, QA and install views.

use std::path::Path;

use crate::{abi::soname_stem, read, RecipeId};

#[derive(Debug)]
pub struct ParseError {
    pub file: String,
    pub line: usize,
    pub message: String,
}

impl ParseError {
    fn at(file: &str, line: usize, message: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            line,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} line {}: {}", self.file, self.line, self.message)
    }
}

/// One documented ABI-guard exception (`config/abi-exclusions.conf`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbiExclusion {
    pub id: String,
    pub reason: String,
    pub review_by: String,
    pub line: usize,
}

/// Parse `config/abi-exclusions.conf` content: `id|reason|review-by` per
/// line, strict; the loader validates the shape but does not enforce the
/// review date (the file's own header is the normative format doc).
pub fn parse_abi_exclusions(content: &str, file: &str) -> Result<Vec<AbiExclusion>, ParseError> {
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('|').collect();
        if fields.len() != 3 {
            return Err(ParseError::at(
                file,
                line_no,
                "invalid abi-exclusions entry (expected 'id|reason|review-by')",
            ));
        }
        let id = fields[0].trim();
        let reason = fields[1].trim();
        let review_by = fields[2].trim();
        if RecipeId::new(id).is_err() {
            return Err(ParseError::at(
                file,
                line_no,
                format!("invalid abi-exclusions id '{id}' (allowed: A-Za-z0-9._+-)"),
            ));
        }
        if reason.is_empty() {
            return Err(ParseError::at(
                file,
                line_no,
                format!("abi-exclusions entry {id} has no reason"),
            ));
        }
        let iso = {
            let parts: Vec<&str> = review_by.split('-').collect();
            parts.len() == 3
                && parts[0].len() == 4
                && parts[1].len() == 2
                && parts[2].len() == 2
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        };
        if !iso {
            return Err(ParseError::at(
                file,
                line_no,
                format!("abi-exclusions entry {id} has no ISO review-by date"),
            ));
        }
        if seen.iter().any(|s| s == id) {
            return Err(ParseError::at(
                file,
                line_no,
                format!("duplicate abi-exclusions id: {id}"),
            ));
        }
        seen.push(id.to_string());
        out.push(AbiExclusion {
            id: id.to_string(),
            reason: reason.to_string(),
            review_by: review_by.to_string(),
            line: line_no,
        });
    }
    Ok(out)
}

/// The install and hook views intentionally use different SONAME normalization.
#[derive(Clone, Copy)]
pub enum MatchContext {
    Engine,
    Hook,
}

impl MatchContext {
    pub fn covers<'a>(self, ids: impl IntoIterator<Item = &'a str>, name: &str) -> bool {
        let target = match self {
            Self::Hook if name.starts_with('/') => name.rsplit('/').next().unwrap_or(name),
            _ => name,
        };
        let stem = match self {
            Self::Engine => soname_stem(target),
            Self::Hook => Some(soname_stem_trim(target)),
        };
        ids.into_iter().any(|id| id == target || Some(id) == stem)
    }
}

/// Strip trailing `.<digits>` components (`libfoo.so.1.2` -> `libfoo.so`).
pub fn soname_stem_trim(name: &str) -> &str {
    let mut s = name;
    while let Some(dot) = s.rfind('.') {
        let tail = &s[dot + 1..];
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            s = &s[..dot];
        } else {
            break;
        }
    }
    s
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbiExclusions {
    entries: Vec<AbiExclusion>,
}

impl AbiExclusions {
    pub fn load(path: &Path) -> Result<Self, String> {
        Self::parse(path, &read::required(path)?)
    }

    pub fn load_optional(path: &Path) -> Result<Option<Self>, String> {
        read::optional(path)?
            .map(|text| Self::parse(path, &text))
            .transpose()
    }

    pub fn parse(path: &Path, text: &str) -> Result<Self, String> {
        parse_abi_exclusions(text, &path.to_string_lossy())
            .map(|entries| Self { entries })
            .map_err(|err| err.to_string())
    }

    pub fn covers(&self, name: &str) -> bool {
        MatchContext::Engine.covers(self.ids(), name)
    }

    pub fn covers_hook(&self, name: &str) -> bool {
        MatchContext::Hook.covers(self.ids(), name)
    }

    fn ids(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusion_views_preserve_match_boundaries() {
        let registry = AbiExclusions::parse(
            Path::new("exclusions.conf"),
            "libfoo.so|documented gap|2027-04-01\nfoo|package exception|2027-04-01",
        )
        .unwrap();

        for name in ["foo", "libfoo.so", "libfoo.so.1.2"] {
            assert!(registry.covers(name));
            assert!(registry.covers_hook(name));
        }
        assert!(!registry.covers("/usr/lib/libfoo.so.1.2"));
        assert!(registry.covers_hook("/usr/lib/libfoo.so.1.2"));
        assert!(registry.covers("libfoo.so.preview"));
        assert!(!registry.covers_hook("libfoo.so.preview"));
    }
}
