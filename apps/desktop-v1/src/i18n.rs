//! UI locale: one catalog for the shell and for gpui-kit's own copy.
//!
//! The catalog lives in `locales/ui.yml` and is embedded at build time, so a
//! portable install never reads translation files. Keys are the Chinese source
//! text the code shows; an untranslated string then falls back to exactly that
//! text instead of surfacing a key. `set_language` updates rust-i18n and
//! gpui-kit's component locale together, because they share the process-wide
//! rust-i18n store.
//!
//! A missing English entry is caught by `locales_cover_every_ui_string` in
//! this module's tests, which scans the sources for UI literals.

rust_i18n::i18n!("locales", fallback = "zh-CN");

pub const ZH_CN: &str = "zh-CN";
pub const EN: &str = "en";

pub fn normalize(language: &str) -> &'static str {
    match language {
        EN => EN,
        _ => ZH_CN,
    }
}

/// Switch the whole interface, including gpui-kit's dialogs, settings search
/// and input placeholders.
pub fn set_language(language: &str) {
    let locale = normalize(language);
    rust_i18n::set_locale(locale);
    gpui_kit::component::set_locale(locale);
}

/// Whether the interface is currently English. Used for data-authored labels
/// (theme names) that are not part of the translation catalog.
pub fn is_english() -> bool {
    normalize(&rust_i18n::locale()) == EN
}

/// Translate UI copy for the current locale.
pub fn tr(text: &str) -> String {
    let locale = rust_i18n::locale();
    _rust_i18n_try_translate(&locale, text)
        .map(|translated| translated.into_owned())
        .unwrap_or_else(|| text.to_string())
}

/// Translate a template and substitute its `{name}` placeholders.
///
/// The catalog key is the Chinese template itself, so an untranslated
/// template still reads naturally. Callers keep the shape of the original
/// `format!`, which keeps the placeholder names visible in both languages.
pub fn tr_args(template: &str, args: &[(&str, String)]) -> String {
    let mut text = tr(template);
    for (name, value) in args {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

/// Every Chinese UI string the sources hand to the catalog, plus every
/// catalog entry, must have both locales. Reads the source tree, so it also
/// catches copy added without a translation.
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn source_files() -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        files
    }

    /// The Chinese source strings wrapped in `tr("...")`, `tr_args("...")` or
    /// `t!("...", ...)`. The wrapper must start a token (so `push_str("...")`
    /// and `format!("...")` are not mistaken for one), and the literal may
    /// start on the next line, as rustfmt wraps long calls.
    fn translated_literals(source: &str) -> Vec<String> {
        let mut literals = Vec::new();
        for marker in ["tr(", "t!(", "tr_args("] {
            let mut index = 0;
            while let Some(found) = source[index..].find(marker) {
                let at = index + found;
                index = at + marker.len();
                let before = source[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let mut rest = source[index..].chars().peekable();
                while rest.peek().is_some_and(|c| c.is_whitespace()) {
                    rest.next();
                }
                if rest.next() != Some('"') {
                    continue;
                }
                let mut literal = String::new();
                let mut escaped = false;
                for c in rest {
                    if escaped {
                        literal.push(c);
                        escaped = false;
                    } else if c == '\\' {
                        escaped = true;
                    } else if c == '"' {
                        break;
                    } else {
                        literal.push(c);
                    }
                }
                if literal
                    .chars()
                    .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
                {
                    literals.push(literal);
                }
            }
        }
        literals
    }

    #[test]
    fn the_catalog_translates_and_unknown_text_is_absent() {
        // Look the locale up directly instead of mutating the process-wide
        // locale: other tests render copy under the current locale in
        // parallel.
        assert_eq!(
            _rust_i18n_try_translate(EN, "语言").as_deref(),
            Some("Language")
        );
        assert_eq!(
            _rust_i18n_try_translate(ZH_CN, "语言").as_deref(),
            Some("语言")
        );
        assert!(_rust_i18n_try_translate(EN, "未翻译的临时文案").is_none());
    }

    #[test]
    fn locales_cover_every_ui_string() {
        let mut used: BTreeSet<String> = BTreeSet::new();
        for file in source_files() {
            let source = std::fs::read_to_string(&file).unwrap_or_default();
            used.extend(translated_literals(&source));
        }
        assert!(!used.is_empty(), "the scan found no translated strings");

        let catalog =
            std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("locales/ui.yml"))
                .expect("locales/ui.yml");
        for literal in used {
            let quoted = format!("\"{literal}\":");
            let entry = catalog
                .split(quoted.as_str())
                .nth(1)
                .unwrap_or_else(|| panic!("missing catalog entry for {literal:?}"));
            // Both locales must be present before the next entry starts.
            let block = &entry[..entry.find("\n\"").unwrap_or(entry.len())];
            assert!(
                block.contains("en:") && !block.contains("en: \"\""),
                "missing English text for {literal:?}"
            );
            assert!(
                block.contains("zh-CN:"),
                "missing zh-CN text for {literal:?}"
            );
        }
    }
}
