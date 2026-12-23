use std::sync::{Arc, OnceLock};

use crate::Mode;
use anyhow::{Context, Result, ensure};
use caber_audio::{
    device::{self, DeviceInfo, DeviceOptions},
    dsp::{Activation, CaptureSettings},
    worker::{self, RunningAudio},
};
use caber_client::media::Media;
use caber_proto::packets::Profile;
use eframe::egui::{self, Color32 as Color, CornerRadius, RichText as Text, Stroke};
use egui_phosphor::regular as icon;
use global_hotkey::hotkey::HotKey;
use serde::{Deserialize, Serialize};

#[derive(Default)]
struct Devices {
    entries: Vec<DeviceInfo>,
    errors: Vec<String>,
}

impl Devices {
    fn scan(ctx: egui::Context) -> Arc<OnceLock<Self>> {
        let result = Arc::new(OnceLock::new());
        let slot = result.clone();
        std::thread::spawn(move || {
            let mut list = Self::default();
            for host in device::hosts() {
                match device::list_devices(host) {
                    Ok(entries) => list.entries.extend(entries),
                    Err(e) => list.errors.push(format!("{}: {e}", host.name())),
                }
            }
            let _ = slot.set(list);
            ctx.request_repaint();
        });
        result
    }

    fn picker(&self, ui: &mut egui::Ui, label: &str, selected: &mut Option<String>, input: bool) {
        let default = "Default";
        let name = |d: &DeviceInfo| format!("{} ({})", d.name, d.id.host().name());
        let current = match selected {
            None => default.to_owned(),
            Some(id) => self
                .entries
                .iter()
                .find(|d| d.id.to_string() == *id)
                .map(name)
                .unwrap_or_else(|| format!("Unavailable: {id}")),
        };
        ui.label(Text::new(label).color(super::DIM).size(12.5));
        egui::ComboBox::from_id_salt(label)
            .width(ui.available_width())
            .truncate()
            .selected_text(current)
            .show_ui(ui, |ui| {
                ui.selectable_value(selected, None, default);
                for d in self
                    .entries
                    .iter()
                    .filter(|d| if input { d.input } else { d.output })
                {
                    ui.selectable_value(selected, Some(d.id.to_string()), name(d))
                        .on_hover_text(d.id.to_string());
                }
            });
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum SettingsTab {
    #[default]
    Audio,
    Hotkeys,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HotkeySlot {
    Ptt,
    Mute,
    Deafen,
    Away,
    NextServer,
}

fn egui_key_to_hotkey_name(key: egui::Key) -> Option<&'static str> {
    use egui::Key as K;
    Some(match key {
        K::A => "A",
        K::B => "B",
        K::C => "C",
        K::D => "D",
        K::E => "E",
        K::F => "F",
        K::G => "G",
        K::H => "H",
        K::I => "I",
        K::J => "J",
        K::K => "K",
        K::L => "L",
        K::M => "M",
        K::N => "N",
        K::O => "O",
        K::P => "P",
        K::Q => "Q",
        K::R => "R",
        K::S => "S",
        K::T => "T",
        K::U => "U",
        K::V => "V",
        K::W => "W",
        K::X => "X",
        K::Y => "Y",
        K::Z => "Z",
        K::Num0 => "0",
        K::Num1 => "1",
        K::Num2 => "2",
        K::Num3 => "3",
        K::Num4 => "4",
        K::Num5 => "5",
        K::Num6 => "6",
        K::Num7 => "7",
        K::Num8 => "8",
        K::Num9 => "9",
        K::F1 => "F1",
        K::F2 => "F2",
        K::F3 => "F3",
        K::F4 => "F4",
        K::F5 => "F5",
        K::F6 => "F6",
        K::F7 => "F7",
        K::F8 => "F8",
        K::F9 => "F9",
        K::F10 => "F10",
        K::F11 => "F11",
        K::F12 => "F12",
        K::F13 => "F13",
        K::F14 => "F14",
        K::F15 => "F15",
        K::F16 => "F16",
        K::F17 => "F17",
        K::F18 => "F18",
        K::F19 => "F19",
        K::F20 => "F20",
        K::F21 => "F21",
        K::F22 => "F22",
        K::F23 => "F23",
        K::F24 => "F24",
        K::Space => "Space",
        K::Tab => "Tab",
        K::Enter => "Enter",
        K::Backspace => "Backspace",
        K::Delete => "Delete",
        K::Insert => "Insert",
        K::Home => "Home",
        K::End => "End",
        K::PageUp => "PageUp",
        K::PageDown => "PageDown",
        K::ArrowUp => "ArrowUp",
        K::ArrowDown => "ArrowDown",
        K::ArrowLeft => "ArrowLeft",
        K::ArrowRight => "ArrowRight",
        K::Minus => "Minus",
        K::Equals => "Equal",
        K::OpenBracket => "BracketLeft",
        K::CloseBracket => "BracketRight",
        K::Semicolon => "Semicolon",
        K::Quote => "Quote",
        K::Comma => "Comma",
        K::Period => "Period",
        K::Slash => "Slash",
        K::Backslash => "Backslash",
        K::Backtick => "Backquote",
        _ => return None,
    })
}

fn format_captured_hotkey(modifiers: egui::Modifiers, key: egui::Key) -> Option<String> {
    let key_name = egui_key_to_hotkey_name(key)?;
    let mut parts = Vec::with_capacity(4);
    if modifiers.ctrl {
        parts.push("Ctrl");
    }
    if modifiers.alt {
        parts.push("Alt");
    }
    if modifiers.shift {
        parts.push("Shift");
    }
    if modifiers.mac_cmd {
        parts.push("Super");
    }
    parts.push(key_name);
    let spec = parts.join("+");
    spec.parse::<HotKey>().ok()?;
    Some(spec)
}

pub(super) fn parse_egui_hotkey(spec: &str) -> Option<(egui::Modifiers, egui::Key)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut mods = egui::Modifiers::NONE;
    let mut key = None;
    for part in trimmed.split('+') {
        let token = part.trim();
        if token.eq_ignore_ascii_case("ctrl") || token.eq_ignore_ascii_case("control") {
            mods.ctrl = true;
        } else if token.eq_ignore_ascii_case("alt") || token.eq_ignore_ascii_case("option") {
            mods.alt = true;
        } else if token.eq_ignore_ascii_case("shift") {
            mods.shift = true;
        } else if token.eq_ignore_ascii_case("super")
            || token.eq_ignore_ascii_case("meta")
            || token.eq_ignore_ascii_case("cmd")
        {
            mods.mac_cmd = true;
        } else {
            key = hotkey_name_to_egui_key(token);
        }
    }
    Some((mods, key?))
}

fn hotkey_name_to_egui_key(name: &str) -> Option<egui::Key> {
    use egui::Key as K;
    let upper = name.to_ascii_uppercase();
    let norm = upper
        .strip_prefix("KEY")
        .or_else(|| upper.strip_prefix("DIGIT"))
        .unwrap_or(&upper);
    Some(match norm {
        "A" => K::A,
        "B" => K::B,
        "C" => K::C,
        "D" => K::D,
        "E" => K::E,
        "F" => K::F,
        "G" => K::G,
        "H" => K::H,
        "I" => K::I,
        "J" => K::J,
        "K" => K::K,
        "L" => K::L,
        "M" => K::M,
        "N" => K::N,
        "O" => K::O,
        "P" => K::P,
        "Q" => K::Q,
        "R" => K::R,
        "S" => K::S,
        "T" => K::T,
        "U" => K::U,
        "V" => K::V,
        "W" => K::W,
        "X" => K::X,
        "Y" => K::Y,
        "Z" => K::Z,
        "0" => K::Num0,
        "1" => K::Num1,
        "2" => K::Num2,
        "3" => K::Num3,
        "4" => K::Num4,
        "5" => K::Num5,
        "6" => K::Num6,
        "7" => K::Num7,
        "8" => K::Num8,
        "9" => K::Num9,
        "F1" => K::F1,
        "F2" => K::F2,
        "F3" => K::F3,
        "F4" => K::F4,
        "F5" => K::F5,
        "F6" => K::F6,
        "F7" => K::F7,
        "F8" => K::F8,
        "F9" => K::F9,
        "F10" => K::F10,
        "F11" => K::F11,
        "F12" => K::F12,
        "F13" => K::F13,
        "F14" => K::F14,
        "F15" => K::F15,
        "F16" => K::F16,
        "F17" => K::F17,
        "F18" => K::F18,
        "F19" => K::F19,
        "F20" => K::F20,
        "F21" => K::F21,
        "F22" => K::F22,
        "F23" => K::F23,
        "F24" => K::F24,
        "SPACE" => K::Space,
        "TAB" => K::Tab,
        "ENTER" => K::Enter,
        "BACKSPACE" => K::Backspace,
        "DELETE" => K::Delete,
        "INSERT" => K::Insert,
        "HOME" => K::Home,
        "END" => K::End,
        "PAGEUP" => K::PageUp,
        "PAGEDOWN" => K::PageDown,
        "ARROWUP" | "UP" => K::ArrowUp,
        "ARROWDOWN" | "DOWN" => K::ArrowDown,
        "ARROWLEFT" | "LEFT" => K::ArrowLeft,
        "ARROWRIGHT" | "RIGHT" => K::ArrowRight,
        "MINUS" => K::Minus,
        "EQUAL" | "EQUALS" => K::Equals,
        "BRACKETLEFT" => K::OpenBracket,
        "BRACKETRIGHT" => K::CloseBracket,
        "SEMICOLON" => K::Semicolon,
        "QUOTE" => K::Quote,
        "COMMA" => K::Comma,
        "PERIOD" => K::Period,
        "SLASH" => K::Slash,
        "BACKSLASH" => K::Backslash,
        "BACKQUOTE" | "GRAVE" => K::Backtick,
        _ => return None,
    })
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Settings {
    input: Option<String>,
    output: Option<String>,
    mode: Mode,
    threshold: f32,
    denoise: bool,
    pub(super) ptt: String,
    pub(super) mute_key: String,
    pub(super) deafen_key: String,
    pub(super) away_key: String,
    pub(super) next_server_key: String,
    #[serde(skip)]
    monitor: bool,
    #[serde(skip)]
    devices: Option<Arc<OnceLock<Devices>>>,
    #[serde(skip)]
    pub(super) tab: SettingsTab,
    #[serde(skip)]
    capturing: Option<HotkeySlot>,
}

impl Default for Settings {
    fn default() -> Self {
        let capture = CaptureSettings::default();
        Self {
            input: None,
            output: None,
            mode: Mode::Ptt,
            threshold: capture.open_dbfs,
            denoise: capture.denoise,
            ptt: "F8".into(),
            mute_key: "Ctrl+Shift+M".into(),
            deafen_key: "Ctrl+Shift+D".into(),
            away_key: "Ctrl+Shift+A".into(),
            next_server_key: String::new(),
            monitor: false,
            devices: None,
            tab: SettingsTab::Audio,
            capturing: None,
        }
    }
}

impl Settings {
    pub(super) fn is_capturing(&self) -> bool {
        self.capturing.is_some()
    }
    pub(super) fn hotkeys(&self) -> crate::desktop::Hotkeys {
        crate::desktop::Hotkeys {
            ptt: self.ptt.clone(),
            mute: self.mute_key.clone(),
            deafen: self.deafen_key.clone(),
            away: self.away_key.clone(),
            next_server: self.next_server_key.clone(),
        }
    }
    pub(super) fn overrides(&mut self, args: &crate::Args) {
        if let Some(key) = &args.ptt {
            self.ptt.clone_from(key);
        }
        if let Some(mode) = args.mode {
            self.mode = mode;
        }
        if args.no_denoise {
            self.denoise = false;
        }
        if args.input.is_some() {
            self.input.clone_from(&args.input);
        }
        if args.output.is_some() {
            self.output.clone_from(&args.output);
        }
    }
    fn options(&self) -> Result<DeviceOptions> {
        let options = DeviceOptions {
            host: None,
            input_id: self
                .input
                .as_deref()
                .map(str::parse)
                .transpose()
                .context("Invalid microphone ID")?,
            output_id: self
                .output
                .as_deref()
                .map(str::parse)
                .transpose()
                .context("Invalid output device ID")?,
        };
        if let (Some(input), Some(output)) = (&options.input_id, &options.output_id) {
            ensure!(
                input.host() == output.host(),
                "Select devices from the same audio host or leave one on Default."
            );
        }
        Ok(options)
    }

    pub(super) fn start(&self) -> Result<(RunningAudio, Media)> {
        let (running, port) =
            worker::start(&self.options()?, Profile::Voice, 64).context("Failed to start audio")?;
        let mut media = Media::new(port);
        let capture = &mut media.controls.capture;
        capture.activation = match self.mode {
            Mode::Ptt => Activation::PushToTalk,
            Mode::Vad => Activation::Vad,
            Mode::Continuous => Activation::Continuous,
        };
        capture.denoise = self.denoise;
        let hysteresis = capture.open_dbfs - capture.close_dbfs;
        capture.open_dbfs = self.threshold;
        capture.close_dbfs = self.threshold - hysteresis;
        media.controls.monitor = self.monitor;
        // Apply controls even when there is no active session to tick.
        media.release()?;
        Ok((running, media))
    }

    fn slot_mut(&mut self, slot: HotkeySlot) -> &mut String {
        match slot {
            HotkeySlot::Ptt => &mut self.ptt,
            HotkeySlot::Mute => &mut self.mute_key,
            HotkeySlot::Deafen => &mut self.deafen_key,
            HotkeySlot::Away => &mut self.away_key,
            HotkeySlot::NextServer => &mut self.next_server_key,
        }
    }

    fn poll_key_capture(&mut self, ctx: &egui::Context) {
        let Some(slot) = self.capturing else {
            return;
        };
        let captured = ctx.input(|i| {
            for ev in &i.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = ev
                {
                    if *key == egui::Key::Escape {
                        return Some(None);
                    }
                    if let Some(spec) = format_captured_hotkey(*modifiers, *key) {
                        return Some(Some(spec));
                    }
                }
            }
            None
        });
        if let Some(result) = captured {
            if let Some(spec) = result {
                *self.slot_mut(slot) = spec;
            }
            self.capturing = None;
        }
    }

    fn hotkey_row(&mut self, ui: &mut egui::Ui, slot: HotkeySlot, glyph: &str, label: &str) {
        let active = self.capturing == Some(slot);
        let current = self.slot_mut(slot).clone();
        ui.horizontal(|ui| {
            ui.colored_label(super::MINT, Text::new(glyph).size(15.));
            ui.label(Text::new(label).color(super::INK));
        });
        ui.horizontal(|ui| {
            let (btn_text, fill, stroke) = if active {
                (
                    Text::new("Press any key… (Esc)")
                        .color(Color::WHITE)
                        .strong(),
                    super::ACCENT,
                    Stroke::new(1.5_f32, super::MINT),
                )
            } else if current.is_empty() {
                (
                    Text::new("Click to bind").color(super::DIM),
                    Color::from_rgb(22, 34, 48),
                    Stroke::new(1.0_f32, Color::from_rgb(44, 66, 84)),
                )
            } else {
                (
                    Text::new(&current).color(super::MINT).strong().monospace(),
                    Color::from_rgb(24, 44, 62),
                    Stroke::new(1.0_f32, Color::from_rgb(56, 118, 156)),
                )
            };
            let btn = egui::Button::new(btn_text)
                .fill(fill)
                .stroke(stroke)
                .corner_radius(CornerRadius::same(6))
                .min_size(egui::vec2(185.0, 28.0));
            if ui
                .add(btn)
                .on_hover_text("Click and press any key or shortcut")
                .clicked()
            {
                self.capturing = if active { None } else { Some(slot) };
            }
            if !current.is_empty()
                && super::tool(ui, icon::X, "Clear binding", super::DIM).clicked()
            {
                self.slot_mut(slot).clear();
                if active {
                    self.capturing = None;
                }
            }
        });
        ui.end_row();
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        open: &mut bool,
        metrics: Option<(f32, u64, u64)>,
    ) -> bool {
        if !*open {
            self.capturing = None;
            return false;
        }
        self.poll_key_capture(ctx);
        let mut apply = false;
        egui::Window::new(format!("{}  Audio & Hotkeys", icon::SLIDERS_HORIZONTAL))
            .open(open)
            .collapsible(false)
            .default_width(500.0)
            .default_height(520.0)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.horizontal(|ui| {
                    let audio_sel = self.tab == SettingsTab::Audio;
                    let keys_sel = self.tab == SettingsTab::Hotkeys;
                    if super::pill_tab(
                        ui,
                        audio_sel,
                        &format!("{}  Audio & Voice", icon::MICROPHONE),
                    )
                    .clicked()
                    {
                        self.tab = SettingsTab::Audio;
                        self.capturing = None;
                    }
                    if super::pill_tab(
                        ui,
                        keys_sel,
                        &format!("{}  Fast Keybinds", icon::KEYBOARD),
                    )
                    .clicked()
                    {
                        self.tab = SettingsTab::Hotkeys;
                    }
                });
                ui.separator();

                match self.tab {
                    SettingsTab::Audio => {
                        super::card(ui, |ui| {
                            ui.label(
                                Text::new(format!("{}  Audio Devices", icon::HEADPHONES))
                                    .size(14.5)
                                    .strong()
                                    .color(super::MINT),
                            );
                            ui.add_space(4.0);
                            let scan =
                                self.devices.get_or_insert_with(|| Devices::scan(ctx.clone()));
                            if let Some(list) = scan.get() {
                                list.picker(ui, "Microphone", &mut self.input, true);
                                ui.add_space(4.0);
                                list.picker(ui, "Output device", &mut self.output, false);
                                if !list.errors.is_empty() {
                                    ui.collapsing("Device scan errors", |ui| {
                                        for error in &list.errors {
                                            ui.colored_label(super::RED, error);
                                        }
                                    });
                                }
                                ui.add_space(4.0);
                                if ui
                                    .button(format!("{}  Refresh devices", icon::ARROWS_CLOCKWISE))
                                    .clicked()
                                {
                                    *scan = Devices::scan(ctx.clone());
                                }
                            } else {
                                ui.colored_label(super::DIM, "Scanning audio devices…");
                            }
                        });

                        super::card(ui, |ui| {
                            ui.label(
                                Text::new(format!("{}  Voice Transmission", icon::WAVEFORM))
                                    .size(14.5)
                                    .strong()
                                    .color(super::MINT),
                            );
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.radio_value(&mut self.mode, Mode::Ptt, "Push-to-Talk (PTT)");
                                ui.radio_value(&mut self.mode, Mode::Vad, "Voice Activity (VAD)");
                                ui.radio_value(&mut self.mode, Mode::Continuous, "Continuous");
                            });
                            ui.add_enabled(
                                self.mode == Mode::Vad,
                                egui::Slider::new(&mut self.threshold, -80.0..=-5.0)
                                    .text("VAD threshold")
                                    .suffix(" dBFS")
                                    .fixed_decimals(0),
                            );
                            ui.checkbox(&mut self.denoise, "RNNoise noise suppression");
                        });

                        super::card(ui, |ui| {
                            ui.label(
                                Text::new(format!("{}  Microphone Test", icon::PULSE))
                                    .size(14.5)
                                    .strong()
                                    .color(super::MINT),
                            );
                            ui.add_space(4.0);
                            if let Some((db, errors, dropped)) = metrics {
                                let level = ((db + 80.0) / 80.0).clamp(0.0, 1.0);
                                ui.add(
                                    egui::ProgressBar::new(level)
                                        .fill(if level > 0.85 {
                                            super::RED
                                        } else {
                                            super::GREEN
                                        })
                                        .text(format!("{db:.1} dBFS")),
                                );
                                ui.colored_label(
                                    super::DIM,
                                    format!("Errors: {errors}   ·   Dropped: {dropped}"),
                                );
                                ctx.request_repaint_after(std::time::Duration::from_millis(80));
                            } else {
                                ui.colored_label(super::DIM, "No signal level data");
                            }
                            ui.checkbox(
                                &mut self.monitor,
                                "Hear yourself instead of transmitting to server",
                            );
                            ui.colored_label(
                                super::DIM,
                                "Put on headphones and click Apply to test. Monitor mode is not saved.",
                            );
                        });
                    }
                    SettingsTab::Hotkeys => {
                        super::card(ui, |ui| {
                            ui.label(
                                Text::new(format!("{}  Quick Keybind Capture", icon::KEYBOARD))
                                    .size(14.5)
                                    .strong()
                                    .color(super::MINT),
                            );
                            ui.colored_label(
                                super::DIM,
                                "Click any binding below, then press the key or shortcut you want to assign.",
                            );
                            ui.add_space(8.0);
                            egui::Grid::new("hotkeys_grid")
                                .num_columns(2)
                                .spacing([16.0, 10.0])
                                .show(ui, |ui| {
                                    self.hotkey_row(
                                        ui,
                                        HotkeySlot::Ptt,
                                        icon::WAVEFORM,
                                        "Push-to-Talk (PTT)",
                                    );
                                    self.hotkey_row(
                                        ui,
                                        HotkeySlot::Mute,
                                        icon::MICROPHONE_SLASH,
                                        "Mute / Unmute Mic",
                                    );
                                    self.hotkey_row(
                                        ui,
                                        HotkeySlot::Deafen,
                                        icon::SPEAKER_SLASH,
                                        "Deafen / Undeafen",
                                    );
                                    self.hotkey_row(
                                        ui,
                                        HotkeySlot::Away,
                                        icon::MOON,
                                        "Toggle Away",
                                    );
                                    self.hotkey_row(
                                        ui,
                                        HotkeySlot::NextServer,
                                        icon::ARROWS_LEFT_RIGHT,
                                        "Next Server Tab",
                                    );
                                });
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .button(format!(
                                        "{}  Reset Defaults",
                                        icon::ARROW_COUNTER_CLOCKWISE
                                    ))
                                    .clicked()
                                {
                                    let def = crate::desktop::Hotkeys::default();
                                    self.ptt = def.ptt;
                                    self.mute_key = def.mute;
                                    self.deafen_key = def.deafen;
                                    self.away_key = def.away;
                                    self.next_server_key = def.next_server;
                                    self.capturing = None;
                                }
                            });
                            ui.add_space(4.0);
                            if cfg!(target_os = "linux")
                                && std::env::var_os("WAYLAND_DISPLAY").is_some()
                            {
                                ui.colored_label(
                                    super::DIM,
                                    "Wayland: shortcuts work in-app immediately; global shortcuts use the desktop portal.",
                                );
                            } else {
                                ui.colored_label(
                                    super::DIM,
                                    "Hotkeys are applied immediately when you click Apply & Save.",
                                );
                            }
                        });
                    }
                }

                ui.add_space(4.0);
                ui.separator();
                let mut seen: Vec<(HotKey, &str)> = Vec::new();
                let mut error: Option<String> = None;
                for (label, raw) in [
                    ("Push-to-Talk", self.ptt.as_str()),
                    ("Mute Mic", self.mute_key.as_str()),
                    ("Deafen", self.deafen_key.as_str()),
                    ("Away", self.away_key.as_str()),
                    ("Next Server", self.next_server_key.as_str()),
                ] {
                    let t = raw.trim();
                    if t.is_empty() {
                        continue;
                    }
                    match t.parse::<HotKey>() {
                        Err(_) => {
                            error = Some(format!(
                                "Invalid hotkey for {label}: \"{t}\" (e.g. F8, Ctrl+Shift+M)."
                            ));
                            break;
                        }
                        Ok(hk) => {
                            if let Some((_, other)) = seen.iter().find(|(k, _)| k.id() == hk.id()) {
                                error = Some(format!(
                                    "Duplicate hotkey \"{t}\" used by both {other} and {label}."
                                ));
                                break;
                            }
                            seen.push((hk, label));
                        }
                    }
                }
                if error.is_none() {
                    error = self.options().err().map(|e| e.to_string());
                }
                if let Some(error) = error {
                    ui.colored_label(super::RED, error);
                } else {
                    ui.horizontal(|ui| {
                        if super::primary(ui, &format!("{}  Apply & Save", icon::CHECK)) {
                            self.ptt = self.ptt.trim().to_owned();
                            self.mute_key = self.mute_key.trim().to_owned();
                            self.deafen_key = self.deafen_key.trim().to_owned();
                            self.away_key = self.away_key.trim().to_owned();
                            self.next_server_key = self.next_server_key.trim().to_owned();
                            self.capturing = None;
                            apply = true;
                        }
                    });
                }
            });
        apply
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_hotkeys_parse_cleanly() {
        assert_eq!(
            format_captured_hotkey(egui::Modifiers::NONE, egui::Key::F8).as_deref(),
            Some("F8")
        );
        assert_eq!(
            format_captured_hotkey(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, egui::Key::M)
                .as_deref(),
            Some("Ctrl+Shift+M")
        );
        assert_eq!(
            format_captured_hotkey(egui::Modifiers::ALT, egui::Key::Space).as_deref(),
            Some("Alt+Space")
        );
    }
}
