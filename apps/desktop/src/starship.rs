//! The bundled Starship binary and the preset files the prompt dropdown uses.
//!
//! Starship is a single self-contained executable. It is embedded here so a
//! fresh checkout or a portable `hive-deck.exe` works without a separate
//! installer; the file is unpacked into the app's state folder on first use.

use std::fs;
use std::path::{Path, PathBuf};

use hive_config::ShellPrompt;
use hive_session::StarshipLaunch;

const BINARY: &[u8] = include_bytes!("../resources/starship/starship.exe");
const LICENSE: &str = include_str!("../resources/starship/LICENSE");

pub struct Preset {
    pub theme: ShellPrompt,
    pub label_en: &'static str,
    pub label_zh: &'static str,
    pub file: &'static str,
    pub toml: &'static str,
}

/// Presets in the order the dropdown presents them. Plain text is first
/// because the shipped Cascadia Mono has no Nerd Font glyphs.
pub const PRESETS: &[Preset] = &[
    Preset {
        theme: ShellPrompt::StarshipPlainText,
        label_en: "Starship Plain Text",
        label_zh: "Starship 纯文本（兼容）",
        file: "plain-text-symbols.toml",
        toml: include_str!("../resources/starship/presets/plain-text-symbols.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipDefault,
        label_en: "Starship Default",
        label_zh: "Starship 默认",
        file: "default.toml",
        toml: include_str!("../resources/starship/presets/default.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipNoNerdFont,
        label_en: "No Nerd Font",
        label_zh: "无 Nerd Font",
        file: "no-nerd-font.toml",
        toml: include_str!("../resources/starship/presets/no-nerd-font.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipBracketed,
        label_en: "Bracketed Segments",
        label_zh: "方括号分段",
        file: "bracketed-segments.toml",
        toml: include_str!("../resources/starship/presets/bracketed-segments.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipPastel,
        label_en: "Pastel Powerline",
        label_zh: "柔和 Powerline",
        file: "pastel-powerline.toml",
        toml: include_str!("../resources/starship/presets/pastel-powerline.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipTokyoNight,
        label_en: "Tokyo Night",
        label_zh: "Tokyo Night",
        file: "tokyo-night.toml",
        toml: include_str!("../resources/starship/presets/tokyo-night.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipGruvbox,
        label_en: "Gruvbox Rainbow",
        label_zh: "Gruvbox 彩虹",
        file: "gruvbox-rainbow.toml",
        toml: include_str!("../resources/starship/presets/gruvbox-rainbow.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipCatppuccin,
        label_en: "Catppuccin Powerline",
        label_zh: "Catppuccin Powerline",
        file: "catppuccin-powerline.toml",
        toml: include_str!("../resources/starship/presets/catppuccin-powerline.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipPure,
        label_en: "Pure",
        label_zh: "Pure",
        file: "pure-preset.toml",
        toml: include_str!("../resources/starship/presets/pure-preset.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipJetpack,
        label_en: "Jetpack",
        label_zh: "Jetpack",
        file: "jetpack.toml",
        toml: include_str!("../resources/starship/presets/jetpack.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipNerdFont,
        label_en: "Nerd Font Symbols",
        label_zh: "Nerd Font 符号",
        file: "nerd-font-symbols.toml",
        toml: include_str!("../resources/starship/presets/nerd-font-symbols.toml"),
    },
];

pub fn preset(theme: ShellPrompt) -> Option<&'static Preset> {
    PRESETS.iter().find(|preset| preset.theme == theme)
}

/// The unpacked tool, shared by every local session.
#[derive(Clone, Debug)]
pub struct Tools {
    exe: PathBuf,
    config_dir: PathBuf,
    cache_dir: PathBuf,
}

impl Tools {
    pub fn launch(&self, theme: ShellPrompt) -> Option<StarshipLaunch> {
        let preset = preset(theme)?;
        Some(StarshipLaunch {
            exe: self.exe.clone(),
            config: self.config_dir.join(preset.file),
            cache: self.cache_dir.clone(),
        })
    }
}

/// Unpack Starship and every preset under `state_path`'s directory. Existing
/// files are kept when their size/contents already match.
pub fn install(state_path: &Path) -> Option<Tools> {
    let dir = state_path.parent()?.join("tools").join("starship");
    if let Err(error) = fs::create_dir_all(&dir) {
        log::warn!("starship: cannot create {}: {error}", dir.display());
        return None;
    }

    let exe = dir.join("starship.exe");
    if fs::metadata(&exe).map(|meta| meta.len()).unwrap_or(0) != BINARY.len() as u64 {
        let temp = dir.join("starship.exe.tmp");
        if let Err(error) = fs::write(&temp, BINARY) {
            log::warn!("starship: cannot write {}: {error}", temp.display());
            return None;
        }
        if exe.exists() {
            let _ = fs::remove_file(&exe);
        }
        if let Err(error) = fs::rename(&temp, &exe) {
            log::warn!("starship: cannot install {}: {error}", exe.display());
            return None;
        }
    }

    let config_dir = dir.join("presets");
    if let Err(error) = fs::create_dir_all(&config_dir) {
        log::warn!("starship: cannot create {}: {error}", config_dir.display());
        return None;
    }
    for preset in PRESETS {
        let path = config_dir.join(preset.file);
        if fs::read_to_string(&path).is_ok_and(|existing| existing == preset.toml) {
            continue;
        }
        if let Err(error) = fs::write(&path, preset.toml) {
            log::warn!("starship: cannot write {}: {error}", path.display());
            return None;
        }
    }

    let cache_dir = dir.join("cache");
    if let Err(error) = fs::create_dir_all(&cache_dir) {
        log::warn!("starship: cannot create {}: {error}", cache_dir.display());
        return None;
    }
    let _ = fs::write(dir.join("LICENSE"), LICENSE);

    log::info!("starship: ready at {}", exe.display());
    Some(Tools {
        exe,
        config_dir,
        cache_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_starship_setting_has_a_preset() {
        for theme in ShellPrompt::ALL {
            if theme == ShellPrompt::System {
                assert!(preset(theme).is_none());
                continue;
            }
            let preset = preset(theme).unwrap_or_else(|| panic!("{theme:?} has no preset"));
            assert!(!preset.label_en.is_empty());
            assert!(!preset.label_zh.is_empty());
            assert!(!preset.file.is_empty());
        }
    }

    #[test]
    fn every_preset_uses_a_unique_file() {
        let mut files = std::collections::HashSet::new();
        for preset in PRESETS {
            assert!(files.insert(preset.file), "duplicate {}", preset.file);
        }
    }

    #[test]
    fn plain_text_is_the_default_and_is_bundled() {
        assert_eq!(ShellPrompt::default(), ShellPrompt::StarshipPlainText);
        assert!(preset(ShellPrompt::StarshipPlainText).is_some());
    }
}
