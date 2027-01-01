// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The names an environment goes by, and how to find them in text.

/// Spellings that mean the same environment.
const ALIASES: &[&[&str]] = &[
    &["production", "prod"],
    &["staging", "stage", "stg"],
    &["development", "develop", "dev"],
];

/// Lower-case names, longest first.
#[derive(Debug, Clone, Default)]
pub struct EnvNames(Vec<String>);

impl EnvNames {
    /// Adds the usual other spellings. Names of one character are dropped: they
    /// would match too much.
    pub fn new<I: IntoIterator<Item = S>, S: AsRef<str>>(names: I) -> Self {
        let mut all = Vec::new();
        for name in names {
            let name = name.as_ref().to_ascii_lowercase();
            match ALIASES.iter().find(|group| group.contains(&name.as_str())) {
                Some(group) => all.extend(group.iter().map(|n| n.to_string())),
                None => all.push(name),
            }
        }
        all.retain(|n| n.len() > 1);
        all.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        all.dedup();
        Self(all)
    }

    pub fn names(&self) -> &[String] {
        &self.0
    }

    /// Each side without the names they share.
    pub(super) fn distinct(&self, other: &Self) -> (Self, Self) {
        let without =
            |a: &Self, b: &Self| Self(a.0.iter().filter(|n| !b.0.contains(n)).cloned().collect());
        (without(self, other), without(other, self))
    }

    /// Where a name stands as a word of its own, so `test` is not found in
    /// `latest`.
    fn find(&self, text: &str) -> Vec<(usize, usize)> {
        let lower = text.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let edge = |i: Option<&u8>| i.is_none_or(|b| !b.is_ascii_alphanumeric());
        let mut found: Vec<(usize, usize)> = Vec::new();
        for name in &self.0 {
            for (start, _) in lower.match_indices(name.as_str()) {
                let end = start + name.len();
                let before = start.checked_sub(1).and_then(|i| bytes.get(i));
                let free = found.iter().all(|&(s, e)| end <= s || start >= e);
                if free && edge(before) && edge(bytes.get(end)) {
                    found.push((start, end));
                }
            }
        }
        found.sort_unstable();
        found
    }

    pub(super) fn mentioned(&self, text: &str) -> bool {
        !self.find(text).is_empty()
    }

    /// The whole text is one of the names.
    pub(super) fn is(&self, text: &str) -> bool {
        self.find(text) == [(0, text.len())]
    }

    /// Each name replaced by the same mark, so that two environments' spellings
    /// of one thing become equal.
    pub(super) fn mask(&self, text: &str) -> String {
        let mut out = String::new();
        let mut last = 0;
        for (start, end) in self.find(text) {
            out.push_str(&text[last..start]);
            out.push('\0');
            last = end;
        }
        out.push_str(&text[last..]);
        out
    }

    /// An object name without the environment, so that `web`, `web-prod` and
    /// `staging-web` are one.
    pub(super) fn strip(&self, name: &str) -> String {
        let masked = self.mask(name);
        if !masked.contains('\0') {
            return masked;
        }
        masked
            .split(['-', '.', '_'])
            .filter(|part| *part != "\0")
            .collect::<Vec<_>>()
            .join("-")
    }
}
