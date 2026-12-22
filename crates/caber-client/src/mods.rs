use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemePalette {
    pub bg: [u8; 3],
    pub panel: [u8; 3],
    pub accent: [u8; 3],
    pub mint: [u8; 3],
    pub green: [u8; 3],
    pub red: [u8; 3],
    pub dim: [u8; 3],
    pub ink: [u8; 3],
    pub primary: [u8; 3],
    pub selection: [u8; 3],
    pub faint_bg: [u8; 3],
    pub border: [u8; 3],
    pub btn_inactive: [u8; 3],
    pub btn_hovered: [u8; 3],
    pub btn_active: [u8; 3],
    pub spacer_line: [u8; 3],
}

impl Default for ThemePalette {
    fn default() -> Self {
        // Default Caber blue and pale-green palette.
        Self {
            bg: [10, 16, 24],
            panel: [16, 25, 36],
            accent: [56, 142, 224],
            mint: [152, 219, 190],
            green: [122, 214, 174],
            red: [244, 118, 130],
            dim: [142, 166, 182],
            ink: [220, 234, 238],
            primary: [39, 114, 194],
            selection: [30, 68, 92],
            faint_bg: [22, 34, 48],
            border: [36, 56, 72],
            btn_inactive: [27, 42, 58],
            btn_hovered: [37, 61, 80],
            btn_active: [44, 78, 96],
            spacer_line: [56, 94, 98],
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ThemeOverride {
    pub bg: Option<String>,
    pub panel: Option<String>,
    pub accent: Option<String>,
    pub mint: Option<String>,
    pub green: Option<String>,
    pub red: Option<String>,
    pub dim: Option<String>,
    pub ink: Option<String>,
    pub primary: Option<String>,
    pub selection: Option<String>,
    pub faint_bg: Option<String>,
    pub border: Option<String>,
    pub btn_inactive: Option<String>,
    pub btn_hovered: Option<String>,
    pub btn_active: Option<String>,
    pub spacer_line: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LocaleMod {
    pub code: String,
    pub name: String,
    #[serde(default)]
    pub strings: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ModCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Supported actions: "chat", "log", "rename"
    #[serde(default = "default_action")]
    pub action: String,
    pub template: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ModHook {
    /// Supported events: "connect", "message", "poke", "member_join"
    pub event: String,
    #[serde(default)]
    pub contains: Option<String>,
    /// Supported actions: "chat", "log"
    #[serde(default = "default_log_action")]
    pub action: String,
    pub template: String,
}

fn default_action() -> String {
    "chat".into()
}

fn default_log_action() -> String {
    "log".into()
}

#[derive(Clone, Debug, Deserialize)]
pub struct ModManifest {
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub theme: Option<ThemeOverride>,
    #[serde(default)]
    pub locale: Option<LocaleMod>,
    #[serde(default)]
    pub commands: Vec<ModCommand>,
    #[serde(default)]
    pub hooks: Vec<ModHook>,
}

fn default_version() -> String {
    "0.1.0".into()
}

#[derive(Clone, Debug)]
pub struct LoadedMod {
    pub manifest: ModManifest,
    pub path: PathBuf,
    pub enabled: bool,
}

#[derive(Clone, Debug)]
pub struct ModContext<'a> {
    pub nick: &'a str,
    pub channel: &'a str,
    pub server: &'a str,
    pub args: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModAction {
    Chat(String),
    Log(String),
    Rename(String),
}

pub struct ModManager {
    pub dir: PathBuf,
    pub mods: Vec<LoadedMod>,
    pub errors: Vec<String>,
}

pub fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

fn apply_color(dst: &mut [u8; 3], src: &Option<String>) {
    if let Some(hex) = src {
        if let Some(rgb) = parse_hex_rgb(hex) {
            *dst = rgb;
        }
    }
}

fn expand(template: &str, ctx: &ModContext<'_>) -> String {
    template
        .replace("{nick}", ctx.nick)
        .replace("{channel}", ctx.channel)
        .replace("{server}", ctx.server)
        .replace("{args}", ctx.args)
}

fn to_action(action: &str, text: String) -> Option<ModAction> {
    if text.trim().is_empty() {
        return None;
    }
    match action.trim().to_ascii_lowercase().as_str() {
        "chat" => Some(ModAction::Chat(text)),
        "log" => Some(ModAction::Log(text)),
        "rename" => Some(ModAction::Rename(text)),
        _ => None,
    }
}

impl ModManager {
    pub fn load(config_dir: &Path, disabled: &BTreeSet<String>) -> Self {
        let dir = config_dir.join("mods");
        let _ = fs::create_dir_all(&dir);
        let mut mods = Vec::new();
        let mut errors = Vec::new();
        let Ok(entries) = fs::read_dir(&dir) else {
            return Self { dir, mods, errors };
        };
        let mut paths = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let manifest = p.join("mod.toml");
                if manifest.is_file() {
                    paths.push(manifest);
                }
            } else if p.extension().and_then(|e| e.to_str()) == Some("toml") {
                paths.push(p);
            }
        }
        paths.sort();
        for path in paths {
            match fs::read_to_string(&path)
                .with_context(|| format!("Reading {}", path.display()))
                .and_then(|raw| {
                    toml::from_str::<ModManifest>(&raw)
                        .with_context(|| format!("Parsing {}", path.display()))
                }) {
                Ok(manifest) => {
                    let enabled = !disabled.contains(&manifest.id);
                    mods.push(LoadedMod {
                        manifest,
                        path,
                        enabled,
                    });
                }
                Err(e) => errors.push(format!("{e:#}")),
            }
        }
        Self { dir, mods, errors }
    }

    pub fn active_theme(&self) -> ThemePalette {
        let mut p = ThemePalette::default();
        for m in self.mods.iter().filter(|m| m.enabled) {
            if let Some(ref t) = m.manifest.theme {
                apply_color(&mut p.bg, &t.bg);
                apply_color(&mut p.panel, &t.panel);
                apply_color(&mut p.accent, &t.accent);
                apply_color(&mut p.mint, &t.mint);
                apply_color(&mut p.green, &t.green);
                apply_color(&mut p.red, &t.red);
                apply_color(&mut p.dim, &t.dim);
                apply_color(&mut p.ink, &t.ink);
                apply_color(&mut p.primary, &t.primary);
                apply_color(&mut p.selection, &t.selection);
                apply_color(&mut p.faint_bg, &t.faint_bg);
                apply_color(&mut p.border, &t.border);
                apply_color(&mut p.btn_inactive, &t.btn_inactive);
                apply_color(&mut p.btn_hovered, &t.btn_hovered);
                apply_color(&mut p.btn_active, &t.btn_active);
                apply_color(&mut p.spacer_line, &t.spacer_line);
            }
        }
        p
    }

    pub fn locales(&self) -> Vec<&LocaleMod> {
        self.mods
            .iter()
            .filter(|m| m.enabled)
            .filter_map(|m| m.manifest.locale.as_ref())
            .collect()
    }

    pub fn run_command(&self, input: &str, ctx: &ModContext<'_>) -> Option<ModAction> {
        let body = input.trim().strip_prefix('/')?;
        let mut parts = body.splitn(2, char::is_whitespace);
        let cmd_name = parts.next()?.trim();
        let args = parts.next().unwrap_or("").trim();
        let full_ctx = ModContext {
            nick: ctx.nick,
            channel: ctx.channel,
            server: ctx.server,
            args,
        };
        for m in self.mods.iter().filter(|m| m.enabled) {
            for cmd in &m.manifest.commands {
                if cmd.name.eq_ignore_ascii_case(cmd_name) {
                    return to_action(&cmd.action, expand(&cmd.template, &full_ctx));
                }
            }
        }
        None
    }

    pub fn match_hooks(&self, event: &str, text: &str, ctx: &ModContext<'_>) -> Vec<ModAction> {
        let mut out = Vec::new();
        for m in self.mods.iter().filter(|m| m.enabled) {
            for hook in &m.manifest.hooks {
                if !hook.event.eq_ignore_ascii_case(event) {
                    continue;
                }
                if let Some(ref needle) = hook.contains {
                    if !text.to_lowercase().contains(&needle.to_lowercase()) {
                        continue;
                    }
                }
                if let Some(act) = to_action(&hook.action, expand(&hook.template, ctx)) {
                    out.push(act);
                }
            }
        }
        out
    }

    pub fn create_sample_mod(&self) -> Result<PathBuf> {
        let folder = self.dir.join("sample-mod");
        fs::create_dir_all(&folder)?;
        let file = folder.join("mod.toml");
        let content = r##"id = "sample-mod"
name = "Deep Sea Sample Mod"
version = "1.0.0"
author = "Caber"
description = "Example mod demonstrating custom theme overrides, chat slash commands, and event hooks."

[theme]
accent = "#4EA8DE"
mint = "#A8E6CF"
primary = "#2A7FBA"

[[commands]]
name = "gg"
description = "Send a GG message to the current channel"
action = "chat"
template = "GG everyone! ({nick} in {channel})"

[[commands]]
name = "shrug"
description = "Send a shrug emoticon with optional text"
action = "chat"
template = "{args} ¯\\_(ツ)_/¯"

[[hooks]]
event = "connect"
action = "log"
template = "[Mod] Connected to {server} as {nick}"
"##;
        fs::write(&file, content)?;
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_mod_theme_commands_and_hooks() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = ModManager::load(tmp.path(), &BTreeSet::new());
        mgr.create_sample_mod().unwrap();
        let mgr = ModManager::load(tmp.path(), &BTreeSet::new());
        assert_eq!(mgr.mods.len(), 1);
        assert!(mgr.errors.is_empty());
        let theme = mgr.active_theme();
        assert_eq!(theme.accent, [0x4E, 0xA8, 0xDE]);
        assert_eq!(theme.mint, [0xA8, 0xE6, 0xCF]);

        let ctx = ModContext {
            nick: "Alex",
            channel: "Lobby",
            server: "Caber Guild",
            args: "",
        };
        assert_eq!(
            mgr.run_command("/gg", &ctx),
            Some(ModAction::Chat("GG everyone! (Alex in Lobby)".into()))
        );
        let hooks = mgr.match_hooks("connect", "", &ctx);
        assert_eq!(
            hooks,
            vec![ModAction::Log(
                "[Mod] Connected to Caber Guild as Alex".into()
            )]
        );
    }

    #[test]
    fn disabled_mod_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = ModManager::load(tmp.path(), &BTreeSet::new());
        mgr.create_sample_mod().unwrap();
        let mut disabled = BTreeSet::new();
        disabled.insert("sample-mod".to_owned());
        let mgr = ModManager::load(tmp.path(), &disabled);
        assert_eq!(mgr.active_theme(), ThemePalette::default());
    }
}
