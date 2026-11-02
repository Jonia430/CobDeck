//! Shared mutation and save semantics for the local and SFTP file backends.
//!
//! Both backends resolve the parent of a mutation and treat a symlink as a
//! link, refuse to move a directory into its own subtree, refuse an existing
//! destination unless the caller asked to replace it, and write a save only
//! when the expected etag still matches. Those rules used to live twice; this
//! crate makes them one authority so a later fix cannot drift between local
//! files and SFTP.
//!
//! IO stays in the backends. Only the decisions are shared, which keeps the
//! trait object-safe and synchronous: the async SFTP calls happen after the
//! decision, using its result.

use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Mutation kinds that share the same destination rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutationKind {
    Rename,
    Copy,
}

/// How a mutation treats a destination that already exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestinationPolicy {
    /// Report the existing entry; the caller offers overwrite/rename instead.
    MustNotExist,
    /// Replace the existing entry (used by explicit overwrite flows).
    Replace,
}

/// Why a mutation was refused. Each backend maps these to its own error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutationProblem {
    /// A directory cannot be moved or copied inside itself.
    DestinationInsideSource,
    /// The destination exists and the policy is [`DestinationPolicy::MustNotExist`].
    DestinationExists,
    /// A symlink is never copied as a file: only the link inside a copied
    /// directory is skipped, a link at the top would copy nothing.
    SymlinkCopySource,
}

/// Result of checking a mutation before touching the filesystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MutationCheck {
    /// Source and destination name the same entry; no IO is needed.
    pub no_op: bool,
}

/// Whether a save may write, and what a stale writer must report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteDecision {
    /// No expected etag, `force`, or the expected etag still matches.
    Proceed,
    /// The caller expected an existing file but it is gone.
    Missing,
    /// Another writer changed the file since it was read.
    Conflict {
        current_etag: String,
        mtime: u64,
        size: u64,
    },
}

/// Everything a backend learned before a rename or copy is decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MutationRequest<'a> {
    pub kind: MutationKind,
    pub from: &'a str,
    pub to: &'a str,
    pub source_is_dir: bool,
    pub source_is_symlink: bool,
    pub destination_exists: bool,
    pub policy: DestinationPolicy,
}

/// The shared policy surface of a file backend.
///
/// Implementations only supply their path comparison rule; every decision is
/// a default method so both backends cannot encode it differently.
pub trait FsOps {
    /// Whether two spellings of the same path address the same entry. Windows
    /// local files are case-insensitive; a POSIX SFTP server is not.
    fn case_insensitive_paths(&self) -> bool;

    fn check_mutation(
        &self,
        request: &MutationRequest<'_>,
    ) -> Result<MutationCheck, MutationProblem> {
        let MutationRequest {
            kind,
            from,
            to,
            source_is_dir,
            source_is_symlink,
            destination_exists,
            policy,
        } = *request;
        if from == to {
            return Ok(MutationCheck { no_op: true });
        }
        if kind == MutationKind::Copy && source_is_symlink {
            return Err(MutationProblem::SymlinkCopySource);
        }
        if source_is_dir && is_under(to, from) {
            return Err(MutationProblem::DestinationInsideSource);
        }
        if destination_exists && policy == DestinationPolicy::MustNotExist {
            // A rename that only changes the case of a Windows path addresses
            // the same file; refusing it would make `a.txt` → `A.txt` fail.
            let case_only_rename = kind == MutationKind::Rename
                && self.case_insensitive_paths()
                && from.eq_ignore_ascii_case(to);
            if !case_only_rename {
                return Err(MutationProblem::DestinationExists);
            }
        }
        Ok(MutationCheck { no_op: false })
    }

    fn evaluate_write(
        &self,
        expected_etag: Option<&str>,
        force: bool,
        current: Option<(&str, u64, u64)>,
    ) -> WriteDecision {
        let Some(expected) = expected_etag.filter(|_| !force) else {
            return WriteDecision::Proceed;
        };
        match current {
            None => WriteDecision::Missing,
            Some((etag, _, _)) if etag == expected => WriteDecision::Proceed,
            Some((etag, mtime, size)) => WriteDecision::Conflict {
                current_etag: etag.to_string(),
                mtime,
                size,
            },
        }
    }

    /// Name for a sibling temp file in the target's directory. The pid and a
    /// process-wide counter keep two concurrent writers from renaming each
    /// other's half-written content into place.
    fn temp_file_name(&self, role: &str) -> String {
        temp_file_name(role)
    }
}

/// Whether `path` is `parent` itself or one of its descendants. Both are
/// normalised relative paths with `/` separators.
fn is_under(path: &str, parent: &str) -> bool {
    path == parent
        || path
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub fn temp_file_name(role: &str) -> String {
    format!(
        ".{}-{role}-{}-{}",
        cob_brand::SLUG,
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Backend {
        case_insensitive: bool,
    }

    impl FsOps for Backend {
        fn case_insensitive_paths(&self) -> bool {
            self.case_insensitive
        }
    }

    fn request<'a>(
        kind: MutationKind,
        from: &'a str,
        to: &'a str,
        dir: bool,
        symlink: bool,
        exists: bool,
        policy: DestinationPolicy,
    ) -> MutationRequest<'a> {
        MutationRequest {
            kind,
            from,
            to,
            source_is_dir: dir,
            source_is_symlink: symlink,
            destination_exists: exists,
            policy,
        }
    }

    fn check(
        kind: MutationKind,
        from: &str,
        to: &str,
        dir: bool,
        symlink: bool,
        exists: bool,
    ) -> Result<MutationCheck, MutationProblem> {
        Backend {
            case_insensitive: false,
        }
        .check_mutation(&request(
            kind,
            from,
            to,
            dir,
            symlink,
            exists,
            DestinationPolicy::MustNotExist,
        ))
    }

    #[test]
    fn the_same_path_is_a_no_op() {
        assert_eq!(
            check(MutationKind::Rename, "a.txt", "a.txt", false, false, true),
            Ok(MutationCheck { no_op: true })
        );
        assert_eq!(
            check(MutationKind::Copy, "src", "src", true, false, true),
            Ok(MutationCheck { no_op: true })
        );
    }

    #[test]
    fn a_directory_cannot_move_into_itself() {
        assert_eq!(
            check(
                MutationKind::Rename,
                "src",
                "src/nested",
                true,
                false,
                false
            ),
            Err(MutationProblem::DestinationInsideSource)
        );
        assert_eq!(
            check(
                MutationKind::Copy,
                "src",
                "src/nested/deep",
                true,
                false,
                false
            ),
            Err(MutationProblem::DestinationInsideSource)
        );
        // A sibling with a shared prefix is not a descendant.
        assert_eq!(
            check(MutationKind::Rename, "src", "src-old/x", true, false, false),
            Ok(MutationCheck { no_op: false })
        );
    }

    #[test]
    fn an_existing_destination_is_refused_unless_replaced() {
        assert_eq!(
            check(MutationKind::Rename, "a.txt", "b.txt", false, false, true),
            Err(MutationProblem::DestinationExists)
        );
        let backend = Backend {
            case_insensitive: false,
        };
        assert_eq!(
            backend.check_mutation(&request(
                MutationKind::Rename,
                "a.txt",
                "b.txt",
                false,
                false,
                true,
                DestinationPolicy::Replace,
            )),
            Ok(MutationCheck { no_op: false })
        );
    }

    #[test]
    fn windows_allows_a_case_only_rename_but_not_a_case_only_copy() {
        let windows = Backend {
            case_insensitive: true,
        };
        assert_eq!(
            windows.check_mutation(&request(
                MutationKind::Rename,
                "notes.txt",
                "Notes.txt",
                false,
                false,
                true,
                DestinationPolicy::MustNotExist,
            )),
            Ok(MutationCheck { no_op: false })
        );
        assert_eq!(
            windows.check_mutation(&request(
                MutationKind::Copy,
                "notes.txt",
                "Notes.txt",
                false,
                false,
                true,
                DestinationPolicy::MustNotExist,
            )),
            Err(MutationProblem::DestinationExists)
        );
        // A POSIX server treats the same spelling as a normal destination.
        assert_eq!(
            check(
                MutationKind::Rename,
                "notes.txt",
                "Notes.txt",
                false,
                false,
                true
            ),
            Err(MutationProblem::DestinationExists)
        );
    }

    #[test]
    fn a_symlink_is_never_the_source_of_a_copy_but_may_be_renamed() {
        assert_eq!(
            check(MutationKind::Copy, "link", "copy", false, true, false),
            Err(MutationProblem::SymlinkCopySource)
        );
        assert_eq!(
            check(MutationKind::Rename, "link", "moved", false, true, false),
            Ok(MutationCheck { no_op: false })
        );
    }

    #[test]
    fn a_save_checks_the_expected_etag_unless_forced() {
        let backend = Backend {
            case_insensitive: false,
        };
        let current = Some(("etag-2", 10, 20));
        assert_eq!(
            backend.evaluate_write(Some("etag-2"), false, current),
            WriteDecision::Proceed
        );
        assert_eq!(
            backend.evaluate_write(Some("etag-1"), false, current),
            WriteDecision::Conflict {
                current_etag: "etag-2".to_string(),
                mtime: 10,
                size: 20,
            }
        );
        assert_eq!(
            backend.evaluate_write(Some("etag-1"), false, None),
            WriteDecision::Missing
        );
        // Force skips the precondition; no expected etag means "create".
        assert_eq!(
            backend.evaluate_write(Some("etag-1"), true, None),
            WriteDecision::Proceed
        );
        assert_eq!(
            backend.evaluate_write(None, false, None),
            WriteDecision::Proceed
        );
    }

    #[test]
    fn temp_names_are_unique_and_stay_in_one_directory() {
        let first = temp_file_name("tmp");
        let second = temp_file_name("tmp");
        assert_ne!(first, second);
        assert!(!first.contains('/') && !first.contains('\\'));
        assert!(first.starts_with('.'));
    }
}
