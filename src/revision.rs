// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

/// A full commit ID. Branches and tags move, so they are resolved once, before
/// anything is rendered, and only the commit is carried from then on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision(String);

impl Revision {
    pub fn parse(s: &str) -> Option<Self> {
        let full = matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
        full.then(|| Self(s.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_full_commit_ids_are_accepted() {
        assert!(Revision::parse(&"a1".repeat(20)).is_some());
        for moving in ["main", "v1.0.0", "HEAD", "a1b2c3d"] {
            assert_eq!(Revision::parse(moving), None, "{moving}");
        }
    }
}
