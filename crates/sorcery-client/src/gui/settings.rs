use std::sync::{Arc, OnceLock};

use crate::Mode;
use anyhow::{Context, Result, ensure};
use eframe::egui;
use global_hotkey::hotkey::HotKey;
use serde::{Deserialize, Serialize};
use sorcery_audio::{
    device::{self, DeviceInfo, DeviceOptions},
    dsp::{Activation, CaptureSettings},
    worker::{self, RunningAudio},
};
use sorcery_client::media::Media;
use sorcery_proto::packets::Profile;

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
        let default = "По умолчанию";
        let name = |d: &DeviceInfo| format!("{} ({})", d.name, d.id.host().name());
        let current = match selected {
            None => default.to_owned(),
            Some(id) => self
                .entries
                .iter()
                .find(|d| d.id.to_string() == *id)
                .map(name)
                .unwrap_or_else(|| format!("Недоступно: {id}")),
        };
        ui.label(label);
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Settings {
    input: Option<String>,
    output: Option<String>,
    mode: Mode,
    threshold: f32,
    denoise: bool,
    pub(super) ptt: String,
    #[serde(skip)]
    monitor: bool,
    #[serde(skip)]
    devices: Option<Arc<OnceLock<Devices>>>,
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
            monitor: false,
            devices: None,
        }
    }
}

impl Settings {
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
                .context("Неверный идентификатор микрофона")?,
            output_id: self
                .output
                .as_deref()
                .map(str::parse)
                .transpose()
                .context("Неверный идентификатор выхода")?,
        };
        if let (Some(input), Some(output)) = (&options.input_id, &options.output_id) {
            ensure!(
                input.host() == output.host(),
                "Выберите устройства одной аудиосистемы или оставьте одно по умолчанию."
            );
        }
        Ok(options)
    }

    pub(super) fn start(&self) -> Result<(RunningAudio, Media)> {
        let (running, port) = worker::start(&self.options()?, Profile::Voice, 64)
            .context("Не удалось запустить аудио")?;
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

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        open: &mut bool,
        metrics: Option<(f32, u64, u64)>,
    ) -> bool {
        let mut apply = false;
        egui::Window::new("Настройки звука")
            .open(open)
            .default_width(460.0)
            .default_height(520.0)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.strong("Аудиоустройства");
                let scan = self.devices.get_or_insert_with(|| Devices::scan(ctx.clone()));
                if let Some(list) = scan.get() {
                    list.picker(ui, "Микрофон", &mut self.input, true);
                    list.picker(ui, "Устройство вывода", &mut self.output, false);
                    if !list.errors.is_empty() {
                        ui.collapsing("Ошибки поиска устройств", |ui| {
                            for error in &list.errors {
                                ui.label(error);
                            }
                        });
                    }
                    if ui.button("Обновить список").clicked() {
                        *scan = Devices::scan(ctx.clone());
                    }
                } else {
                    ui.label("Поиск аудиоустройств…");
                }
                super::section(ui, "Передача голоса");
                ui.horizontal_wrapped(|ui| {
                    ui.radio_value(&mut self.mode, Mode::Ptt, "По клавише (PTT)");
                    ui.radio_value(&mut self.mode, Mode::Vad, "По голосу (VAD)");
                    ui.radio_value(&mut self.mode, Mode::Continuous, "Постоянно");
                });
                ui.add_enabled(self.mode == Mode::Vad,
                    egui::Slider::new(&mut self.threshold, -80.0..=-5.0)
                        .text("Порог VAD").suffix(" dBFS").fixed_decimals(0));
                ui.checkbox(&mut self.denoise, "Шумоподавление RNNoise");
                ui.horizontal(|ui| {
                    ui.label("Глобальная клавиша PTT");
                    ui.add(egui::TextEdit::singleline(&mut self.ptt).desired_width(140.0).hint_text("F8"));
                });
                if cfg!(target_os="linux") && std::env::var_os("WAYLAND_DISPLAY").is_some(){
                    ui.weak("Wayland: при первом запуске сочетание запрашивается через портал. Меняйте уже назначенную клавишу в настройках рабочего стола.");
                }else{
                    ui.colored_label(super::DIM, "Новая клавиша заработает после перезапуска приложения.");
                }
                super::section(ui, "Проверка микрофона");
                if let Some((db, errors, dropped)) = metrics {
                    ui.add(egui::ProgressBar::new(((db + 80.0) / 80.0).clamp(0.0, 1.0))
                        .text(format!("{db:.1} dBFS")));
                    ui.weak(format!("Ошибки: {errors}   Пропущено: {dropped}"));
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                } else {
                    ui.weak("Нет данных об уровне сигнала");
                }
                ui.checkbox(&mut self.monitor, "Слышать себя вместо передачи на сервер");
                ui.colored_label(super::DIM, "Для проверки наденьте наушники и нажмите «Применить». Режим проверки не сохраняется.");
                ui.separator();
                let key = self.ptt.trim().parse::<HotKey>();
                let error = match key {
                    Err(_) => Some("Укажите клавишу, например F8 или Ctrl+F8.".to_owned()),
                    Ok(key) if ["Ctrl+Shift+M", "Ctrl+Shift+D"].iter()
                        .any(|s| s.parse::<HotKey>().ok() == Some(key)) =>
                        Some("Это сочетание уже занято управлением звуком.".to_owned()),
                    Ok(_) => self.options().err().map(|e| e.to_string()),
                };
                if let Some(error) = error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                } else if super::primary(ui, "Применить") {
                    self.ptt = self.ptt.trim().to_owned();
                    apply = true;
                }
            });
        apply
    }
}
