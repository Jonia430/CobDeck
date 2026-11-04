//! The bundled Starship binary and the preset files the prompt dropdown uses.
//!
//! Starship is a single self-contained executable. It is embedded here so a
//! fresh checkout or a portable executable works without a separate
//! installer; the file is unpacked into the app's state folder on first use.

use std::fs;
use std::path::{Path, PathBuf};

use cob_config::ShellPrompt;
use cob_session::StarshipLaunch;

#[cfg(windows)]
const BINARY: &[u8] = include_bytes!("../resources/starship/starship.exe");
const LICENSE: &str = include_str!("../resources/starship/LICENSE");

pub struct Preset {
    pub theme: ShellPrompt,
    pub label_en: &'static str,
    pub label_zh: &'static str,
    pub file: &'static str,
    pub toml: &'static str,
}

/// The styles the dropdown presents. These files are copied verbatim from
/// Starship's own `docs/public/presets/toml` directory, so the prompt is the
/// same one the Starship preset gallery shows. The app bundles the Nerd Font
/// those presets expect; see `crate::fonts`.
pub const PRESETS: &[Preset] = &[
    Preset {
        theme: ShellPrompt::StarshipClassic,
        label_en: "Starship default",
        label_zh: "Starship 默认",
        file: "nerd-font-symbols.toml",
        toml: include_str!("../resources/starship/presets/nerd-font-symbols.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipMinimal,
        label_en: "Pure two-line",
        label_zh: "Pure 极简双行",
        file: "pure-preset.toml",
        toml: include_str!("../resources/starship/presets/pure-preset.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipPastel,
        label_en: "Pastel Powerline",
        label_zh: "Pastel 柔和分段",
        file: "pastel-powerline.toml",
        toml: include_str!("../resources/starship/presets/pastel-powerline.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipTokyoNight,
        label_en: "Tokyo Night",
        label_zh: "Tokyo Night 东京夜",
        file: "tokyo-night.toml",
        toml: include_str!("../resources/starship/presets/tokyo-night.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipGruvbox,
        label_en: "Gruvbox Rainbow",
        label_zh: "Gruvbox 彩虹分段",
        file: "gruvbox-rainbow.toml",
        toml: include_str!("../resources/starship/presets/gruvbox-rainbow.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipCatppuccin,
        label_en: "Catppuccin Powerline",
        label_zh: "Catppuccin 分段",
        file: "catppuccin-powerline.toml",
        toml: include_str!("../resources/starship/presets/catppuccin-powerline.toml"),
    },
    Preset {
        theme: ShellPrompt::StarshipMono,
        label_en: "Plain text symbols",
        label_zh: "纯文本符号",
        file: "plain-text-symbols.toml",
        toml: include_str!("../resources/starship/presets/plain-text-symbols.toml"),
    },
];

pub fn preset(theme: ShellPrompt) -> Option<&'static Preset> {
    PRESETS.iter().find(|preset| preset.theme == theme)
}

/// The unpacked tool, shared by every local session. `current.toml` is the
/// one file all sessions point at, so a theme switch reaches already-running
/// terminals on their next prompt.
#[derive(Clone, Debug)]
pub struct Tools {
    exe: PathBuf,
    current: PathBuf,
    cache_dir: PathBuf,
}

impl Tools {
    pub fn launch(&self) -> StarshipLaunch {
        StarshipLaunch {
            exe: self.exe.clone(),
            config: self.current.clone(),
            cache: self.cache_dir.clone(),
        }
    }

    /// Rewrite the shared config. Existing prompts read it when they next run.
    ///
    /// `System` also leaves a marker in the cache directory so a prompt
    /// function that is already running in a local PowerShell can delegate to
    /// the saved original prompt on its next redraw.
    pub fn set_theme(&self, theme: ShellPrompt) {
        let disabled = self
            .cache_dir
            .join(format!(".{}-prompt-disabled", cob_brand::SLUG));
        if theme == ShellPrompt::System {
            if let Err(error) = cob_persist::write_atomic(&disabled, b"1") {
                log::warn!("starship: cannot write {}: {error}", disabled.display());
            }
            return;
        }
        let _ = fs::remove_file(&disabled);
        let Some(preset) = preset(theme) else {
            return;
        };
        // A running prompt reads this file on its next redraw; writing it in
        // place would let it observe a truncated configuration.
        if let Err(error) = cob_persist::write_atomic(&self.current, preset.toml.as_bytes()) {
            log::warn!("starship: cannot write {}: {error}", self.current.display());
        }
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

    let exe = platform_exe(&dir)?;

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
        if let Err(error) = cob_persist::write_atomic(&path, preset.toml.as_bytes()) {
            log::warn!("starship: cannot write {}: {error}", path.display());
            return None;
        }
    }

    let cache_dir = dir.join("cache");
    if let Err(error) = fs::create_dir_all(&cache_dir) {
        log::warn!("starship: cannot create {}: {error}", cache_dir.display());
        return None;
    }
    let current = dir.join("current.toml");
    if !current.exists()
        && let Err(error) = cob_persist::write_atomic(&current, PRESETS[0].toml.as_bytes())
    {
        log::warn!("starship: cannot write {}: {error}", current.display());
        return None;
    }
    let _ = cob_persist::write_atomic(&dir.join("LICENSE"), LICENSE.as_bytes());
    let _ = cob_persist::write_atomic(
        &dir.join("FONT-LICENSE.txt"),
        crate::fonts::LICENSE.as_bytes(),
    );

    log::info!("starship: ready at {}", exe.display());
    Some(Tools {
        exe,
        current,
        cache_dir,
    })
}

/// The executable every local prompt launches.
///
/// Windows unpacks the embedded binary. Other platforms must not: the bundled
/// artifact is a PE executable and would fail with `Exec format error`, so a
/// system-installed `starship` on `PATH` is used instead.
#[cfg(windows)]
fn platform_exe(dir: &Path) -> Option<PathBuf> {
    let exe = dir.join("starship.exe");
    let installed = fs::metadata(&exe).is_ok_and(|meta| meta.len() == BINARY.len() as u64)
        && fs::read(&exe).is_ok_and(|existing| same_binary(&existing));
    if !installed {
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
    Some(exe)
}

#[cfg(windows)]
fn same_binary(existing: &[u8]) -> bool {
    existing == BINARY
}

#[cfg(not(windows))]
fn platform_exe(_dir: &Path) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("starship"))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_same_length_but_different_binary_is_not_trusted() {
        let mut replacement = BINARY.to_vec();
        replacement[0] ^= 0xff;
        assert!(!same_binary(&replacement));
        assert!(same_binary(BINARY));
    }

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
    fn classic_is_the_default_and_is_bundled() {
        assert_eq!(ShellPrompt::default(), ShellPrompt::StarshipClassic);
        assert!(preset(ShellPrompt::StarshipClassic).is_some());
    }

    #[test]
    fn system_toggles_the_prompt_disable_marker() {
        let root =
            std::env::temp_dir().join(format!("cobdeck-starship-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let tools = Tools {
            exe: root.join("starship.exe"),
            current: root.join("current.toml"),
            cache_dir: root.join("cache"),
        };
        fs::create_dir_all(&tools.cache_dir).unwrap();

        tools.set_theme(ShellPrompt::System);
        assert!(
            tools
                .cache_dir
                .join(format!(".{}-prompt-disabled", cob_brand::SLUG))
                .exists()
        );

        tools.set_theme(ShellPrompt::StarshipClassic);
        assert!(
            !tools
                .cache_dir
                .join(format!(".{}-prompt-disabled", cob_brand::SLUG))
                .exists()
        );
        assert!(tools.current.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
