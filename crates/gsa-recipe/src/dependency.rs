//! Pacman dependency atoms and version constraints shared by both graphs.

use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub enum CmpOp {
    Eq,
    Lt,
    Gt,
    Le,
    Ge,
}

pub struct Atom<'a> {
    pub name: &'a str,
    pub constraint: Option<(CmpOp, &'a str)>,
}

pub fn atom(value: &str) -> Option<Atom<'_>> {
    let (name, tail) = value.split_at(value.find(['=', '<', '>']).unwrap_or(value.len()));
    // Pacman capabilities can contain '@', which GSA reserves in recipe IDs.
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+_.@-".contains(&byte))
    {
        return None;
    }
    if tail.is_empty() {
        return Some(Atom {
            name,
            constraint: None,
        });
    }
    let (prefix, op) = [
        ("<=", CmpOp::Le),
        (">=", CmpOp::Ge),
        ("=", CmpOp::Eq),
        ("<", CmpOp::Lt),
        (">", CmpOp::Gt),
    ]
    .into_iter()
    .find(|(prefix, _)| tail.starts_with(prefix))?;
    let version = &tail[prefix.len()..];
    if version.is_empty()
        || version.contains(['=', '<', '>'])
        || version.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(Atom {
        name,
        constraint: Some((op, version)),
    })
}

pub fn satisfies(
    version: &str,
    constraint: Option<(CmpOp, &str)>,
    comparisons: &mut BTreeMap<(String, String), i32>,
) -> Option<bool> {
    let Some((op, wanted)) = constraint else {
        return Some(true);
    };
    if version.is_empty() {
        return Some(false);
    }
    let key = (version.to_string(), wanted.to_string());
    let cmp = match comparisons.get(&key) {
        Some(&cmp) => cmp,
        None => {
            let cmp = if version == wanted {
                0
            } else {
                crate::sync::vercmp(version, wanted)?
            };
            comparisons.insert(key, cmp);
            cmp
        }
    };
    Some(match op {
        CmpOp::Eq => cmp == 0,
        CmpOp::Lt => cmp < 0,
        CmpOp::Gt => cmp > 0,
        CmpOp::Le => cmp <= 0,
        CmpOp::Ge => cmp >= 0,
    })
}
