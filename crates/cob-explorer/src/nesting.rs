//! File nesting: VS Code's `explorer.fileNesting.*` behavior.
//!
//! A nesting rule pairs a *parent* glob with a comma separated list of *child*
//! globs. When a directory lists both a parent file and files matching its
//! child patterns, the children are displayed underneath the parent instead of
//! at their own sorted position. `${capture}` in a child pattern expands to the
//! text matched by the parent's first `*`.
//!
//! Grouping is a pure projection over a directory listing: the underlying tree
//! keeps every file at its real path, so file operations, selection and reveal
//! keep working unchanged. Nesting can therefore be toggled at runtime without
//! reloading the tree, and a nested file can itself be a parent (for example
//! `index.ts` → `index.js` → `index.js.map`).

use std::collections::{HashMap, HashSet};

use crate::{ExplorerNode, glob::Glob};

/// How a child pattern is evaluated.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ChildTarget {
    /// A plain file name (`package-lock.json`): looked up directly.
    Name(String),
    /// `${capture}` plus fixed text (`${capture}.js`): the name is computed from
    /// the parent capture and looked up directly. This keeps directories with
    /// thousands of same-extension files linear instead of scanning every
    /// sibling for every parent.
    Capture { prefix: String, suffix: String },
    /// Anything else (`tsconfig.*.json`): matched against every candidate.
    Glob,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChildPattern {
    glob: Glob,
    target: ChildTarget,
}

impl ChildPattern {
    fn new(pattern: &str) -> Option<Self> {
        let pattern = pattern.trim();
        let glob = Glob::new(pattern)?;
        Some(Self {
            glob,
            target: child_target(pattern),
        })
    }
}

fn child_target(pattern: &str) -> ChildTarget {
    const CAPTURE: &str = "${capture}";
    let has_wildcards = |text: &str| text.contains(['*', '?', '{', '}']);
    match pattern.find(CAPTURE) {
        Some(index) => {
            let rest = &pattern[index + CAPTURE.len()..];
            if rest.contains(CAPTURE) || has_wildcards(&pattern[..index]) || has_wildcards(rest) {
                return ChildTarget::Glob;
            }
            ChildTarget::Capture {
                prefix: pattern[..index].to_string(),
                suffix: rest.to_string(),
            }
        }
        None if !has_wildcards(pattern) => ChildTarget::Name(pattern.to_string()),
        None => ChildTarget::Glob,
    }
}

/// One compiled parent/children rule.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NestingRule {
    parent: Glob,
    children: Vec<ChildPattern>,
}

/// Compiled nesting behavior for one explorer tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NestingConfig {
    /// `explorer.fileNesting.enabled`.
    pub enabled: bool,
    /// `explorer.fileNesting.expand`: start with nested groups open.
    pub expand: bool,
    /// Rules in configuration order; the first parent pattern that matches a
    /// file wins for that file.
    rules: Vec<NestingRule>,
}

impl NestingConfig {
    /// Compile `(parent, children)` string pairs. Invalid globs and rules with
    /// no usable child pattern are skipped, so a typo in `settings.json` never
    /// disables the whole feature.
    pub fn compile<'a>(
        enabled: bool,
        expand: bool,
        patterns: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Self {
        let mut rules = Vec::new();
        for (parent, children) in patterns {
            let Some(parent) = Glob::new(parent) else {
                continue;
            };
            let children: Vec<ChildPattern> =
                children.split(',').filter_map(ChildPattern::new).collect();
            if children.is_empty() {
                continue;
            }
            rules.push(NestingRule { parent, children });
        }
        Self {
            enabled,
            expand,
            rules,
        }
    }

    pub fn has_rules(&self) -> bool {
        !self.rules.is_empty()
    }
}

/// The nesting result for one sibling listing. Children are stored as indices
/// into the caller's sibling slice, so the caller can render or re-sort without
/// cloning nodes.
#[derive(Clone, Debug, Default)]
pub struct NestingIndex<'a> {
    /// Parent path → sibling indices of its nested children, in listing order.
    pub children: HashMap<&'a str, Vec<usize>>,
    /// Files that are displayed under a parent and therefore hidden from their
    /// own sorted position.
    pub claimed: HashSet<&'a str>,
}

impl<'a> NestingIndex<'a> {
    pub fn is_claimed(&self, path: &str) -> bool {
        self.claimed.contains(path)
    }

    pub fn children_of(&self, path: &str) -> Option<&[usize]> {
        self.children.get(path).map(Vec::as_slice)
    }

    pub fn has_children(&self, path: &str) -> bool {
        self.children.contains_key(path)
    }
}

/// Group sibling files according to `config`. Directories never nest and are
/// never claimed.
pub fn index<'a>(
    config: &NestingConfig,
    siblings: &'a [ExplorerNode],
    show_hidden: bool,
) -> NestingIndex<'a> {
    let mut result = NestingIndex::default();
    if !config.enabled || config.rules.is_empty() {
        return result;
    }

    let candidates: Vec<(usize, &'a ExplorerNode)> = siblings
        .iter()
        .enumerate()
        .filter(|(_, node)| !node.entry.kind.is_dir())
        .filter(|(_, node)| show_hidden || !is_hidden(node))
        .collect();

    // Literal child names and `${capture}` templates are looked up in this map
    // instead of scanning the whole listing for every parent, so a directory
    // with thousands of `.js` files stays linear.
    let mut by_name: HashMap<&'a str, usize> = HashMap::with_capacity(candidates.len());
    // Windows paths are case-insensitive while the capture keeps the parent's
    // case, so a lower-case mirror resolves `Foo.TS` → `Foo.JS`. It only
    // allocates for names that actually contain upper-case characters.
    let mut by_lower_name: HashMap<String, usize> = HashMap::new();
    for (candidate, (_, node)) in candidates.iter().enumerate() {
        by_name.entry(node.entry.name.as_str()).or_insert(candidate);
        if node
            .entry
            .name
            .chars()
            .any(|character| character.is_uppercase())
        {
            by_lower_name
                .entry(node.entry.name.to_lowercase())
                .or_insert(candidate);
        }
    }

    // Claims are assigned in listing order so the result is deterministic for
    // any sort order. A claimed file can still claim its own children, which is
    // what makes `index.ts` → `index.js` → `index.js.map` work.
    let mut parent_of: HashMap<&str, &str> = HashMap::new();
    for (_, parent) in &candidates {
        let Some((rule, matched)) = config.rules.iter().find_map(|rule| {
            rule.parent
                .find(&parent.entry.name)
                .map(|found| (rule, found))
        }) else {
            continue;
        };
        let capture = matched.capture.as_deref();
        for child in &rule.children {
            match &child.target {
                ChildTarget::Name(name) => {
                    if let Some(candidate) = lookup(&by_name, &by_lower_name, name) {
                        claim(&candidates[candidate], parent, &mut result, &mut parent_of);
                    }
                }
                ChildTarget::Capture { prefix, suffix } => {
                    let Some(capture) = capture else {
                        continue;
                    };
                    let name = format!("{prefix}{capture}{suffix}");
                    if let Some(candidate) = lookup(&by_name, &by_lower_name, &name) {
                        claim(&candidates[candidate], parent, &mut result, &mut parent_of);
                    }
                }
                ChildTarget::Glob => {
                    for candidate in &candidates {
                        if child
                            .glob
                            .matches_with_capture(&candidate.1.entry.name, capture)
                        {
                            claim(candidate, parent, &mut result, &mut parent_of);
                        }
                    }
                }
            }
        }
    }

    result
}

/// Resolve a computed child name to a candidate, falling back to the
/// case-insensitive mirror only when the listing contains upper-case names.
fn lookup(
    by_name: &HashMap<&str, usize>,
    by_lower_name: &HashMap<String, usize>,
    name: &str,
) -> Option<usize> {
    by_name.get(name).copied().or_else(|| {
        if by_lower_name.is_empty() {
            return None;
        }
        by_lower_name.get(&name.to_lowercase()).copied()
    })
}

/// Record `child` under `parent` unless it is already claimed or would create a
/// cycle.
fn claim<'a>(
    candidate: &(usize, &'a ExplorerNode),
    parent: &'a ExplorerNode,
    result: &mut NestingIndex<'a>,
    parent_of: &mut HashMap<&'a str, &'a str>,
) {
    let (position, child) = *candidate;
    if child.entry.path == parent.entry.path || result.claimed.contains(child.entry.path.as_str()) {
        return;
    }
    if is_descendant(
        parent_of,
        parent.entry.path.as_str(),
        child.entry.path.as_str(),
    ) {
        return;
    }
    result.claimed.insert(child.entry.path.as_str());
    parent_of.insert(child.entry.path.as_str(), parent.entry.path.as_str());
    result
        .children
        .entry(parent.entry.path.as_str())
        .or_default()
        .push(position);
}

fn is_hidden(node: &ExplorerNode) -> bool {
    node.entry.name.starts_with('.')
}

/// Whether `path` is displayed somewhere below `ancestor` through `parent_of`.
fn is_descendant(parent_of: &HashMap<&str, &str>, path: &str, ancestor: &str) -> bool {
    let mut current = path;
    // The claim map is acyclic by construction; the bound only protects against
    // a future bug turning it into a loop.
    for _ in 0..32 {
        match parent_of.get(current) {
            Some(parent) if *parent == ancestor => return true,
            Some(parent) => current = parent,
            None => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExplorerEntry, ExplorerNode};

    fn file(path: &str) -> ExplorerNode {
        let name = path.rsplit('/').next().unwrap();
        ExplorerNode::new(ExplorerEntry::file(path, name))
    }

    fn config(patterns: &[(&str, &str)]) -> NestingConfig {
        NestingConfig::compile(true, true, patterns.iter().copied())
    }

    fn names(siblings: &[ExplorerNode], indices: &[usize]) -> Vec<String> {
        indices
            .iter()
            .map(|index| siblings[*index].entry.name.clone())
            .collect()
    }

    #[test]
    fn children_are_grouped_under_their_parent() {
        let siblings = vec![
            file("index.js"),
            file("index.js.map"),
            file("index.ts"),
            file("readme.md"),
        ];
        let grouping = index(
            &config(&[("*.ts", "${capture}.js"), ("*.js", "${capture}.js.map")]),
            &siblings,
            false,
        );
        assert!(grouping.is_claimed("index.js"));
        assert!(grouping.is_claimed("index.js.map"));
        assert!(!grouping.is_claimed("readme.md"));
        assert_eq!(
            names(&siblings, grouping.children_of("index.ts").unwrap()),
            vec!["index.js".to_string()]
        );
        assert_eq!(
            names(&siblings, grouping.children_of("index.js").unwrap()),
            vec!["index.js.map".to_string()]
        );
    }

    #[test]
    fn disabled_nesting_claims_nothing() {
        let siblings = vec![file("index.js"), file("index.ts")];
        let mut config = config(&[("*.ts", "${capture}.js")]);
        config.enabled = false;
        let grouping = index(&config, &siblings, false);
        assert!(grouping.claimed.is_empty());
        assert!(grouping.children.is_empty());
    }

    #[test]
    fn hidden_children_are_not_claimed() {
        let siblings = vec![file("index.ts"), file(".index.js")];
        let patterns = config(&[("*.ts", "${capture}.js, .${capture}.js")]);
        let grouping = index(&patterns, &siblings, false);
        assert!(!grouping.is_claimed(".index.js"));
        assert!(grouping.children.is_empty());

        let grouping = index(&patterns, &siblings, true);
        assert!(grouping.is_claimed(".index.js"));
    }

    #[test]
    fn a_file_is_claimed_only_once() {
        let siblings = vec![file("a.js"), file("b.js"), file("a.ts"), file("b.ts")];
        // Both parents match `*.ts`; each child is claimed exactly once and
        // never by its own parent.
        let grouping = index(
            &config(&[("*.ts", "${capture}.js"), ("*.ts", "*.js")]),
            &siblings,
            false,
        );
        assert_eq!(grouping.claimed.len(), 2);
        assert_eq!(grouping.children.len(), 2);
        for children in grouping.children.values() {
            assert_eq!(children.len(), 1, "each parent claims one child");
        }
    }

    #[test]
    fn uppercase_names_still_resolve_capture_children() {
        let siblings = vec![file("Foo.TS"), file("Foo.JS")];
        let grouping = index(&config(&[("*.ts", "${capture}.js")]), &siblings, false);
        assert!(grouping.is_claimed("Foo.JS"));
        assert_eq!(
            names(&siblings, grouping.children_of("Foo.TS").unwrap()),
            vec!["Foo.JS".to_string()]
        );
    }

    #[test]
    fn directories_never_nest() {
        let mut directory = ExplorerNode::new(ExplorerEntry::dir("dist", "dist"));
        directory.children = vec![file("dist/out.js")];
        let siblings = vec![file("index.ts"), directory];
        let grouping = index(&config(&[("*.ts", "*.js, dist")]), &siblings, false);
        assert!(grouping.children.is_empty());
        assert!(!grouping.is_claimed("dist"));
    }

    #[test]
    fn invalid_rules_are_skipped() {
        let config = NestingConfig::compile(true, true, [("", "*.js"), ("*.ts", " , ")]);
        assert!(!config.has_rules());
    }
}
