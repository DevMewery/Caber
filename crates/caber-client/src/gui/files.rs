use caber_client::{files::Transfers, session::State};
use caber_proto::packets::{ClientPacket, FileInfo};
use eframe::egui;
use futures_util::FutureExt;
use rfd::AsyncFileDialog;
use std::{collections::BTreeSet, path::PathBuf, time::Duration};
use tokio::{sync::watch, task::JoinHandle};

#[derive(Default)]
pub(super) struct Files {
    channel: Option<u32>,
    refresh: BTreeSet<u32>,
    delete: Option<u64>,
    jobs: Vec<Job>,
}

#[derive(Default)]
struct Progress {
    path: Option<PathBuf>,
    done: u64,
    total: u64,
}

enum Status {
    Running(JoinHandle<anyhow::Result<()>>),
    Done,
    Cancelled,
    Failed(String),
}

struct Job {
    channel: u32,
    download: Option<String>,
    progress: watch::Receiver<Progress>,
    status: Status,
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Status::Running(task) = &self.status {
            task.abort();
        }
    }
}

impl Job {
    fn start(channel: u32, file: Option<FileInfo>, transfers: Transfers) -> Self {
        let download = file.as_ref().map(|f| f.name.clone());
        let (tx, progress) = watch::channel(Progress::default());
        let task = tokio::spawn(async move {
            let dialog = AsyncFileDialog::new();
            let choice = match &file {
                Some(info) => {
                    dialog
                        .set_title("Save as new file")
                        .set_file_name(&info.name)
                        .save_file()
                        .await
                }
                None => dialog.set_title("Upload to channel").pick_file().await,
            };
            let Some(choice) = choice else {
                return Ok(());
            };
            let path = choice.path();
            tx.send_modify(|p| p.path = Some(path.to_owned()));
            let update = |done, total| {
                tx.send_modify(|p| {
                    p.done = done;
                    p.total = total;
                });
            };
            if let Some(info) = file {
                transfers.download(channel, &info, path, update).await?;
            } else {
                transfers.upload(channel, path, update).await?;
            }
            Ok(())
        });
        Self {
            channel,
            download,
            progress,
            status: Status::Running(task),
        }
    }

    fn running(&self) -> bool {
        matches!(self.status, Status::Running(_))
    }

    fn poll(&mut self, refresh: &mut BTreeSet<u32>) {
        let Status::Running(task) = &mut self.status else {
            return;
        };
        let Some(result) = task.now_or_never() else {
            return;
        };
        let selected = self.progress.borrow().path.is_some();
        // When cancelled, the server may have already received the last block.
        if selected && self.download.is_none() {
            refresh.insert(self.channel);
        }
        self.status = match result {
            Ok(Ok(())) if selected => Status::Done,
            Ok(Ok(())) => Status::Cancelled,
            Ok(Err(err)) => Status::Failed(format!("{err:#}")),
            Err(err) if err.is_cancelled() => Status::Cancelled,
            Err(err) => Status::Failed(err.to_string()),
        };
    }

    fn row(&self, ui: &mut egui::Ui, s: &State) {
        let p = self.progress.borrow();
        let room = s
            .channels
            .get(&self.channel)
            .map_or_else(|| format!("#{}", self.channel), |c| c.name.clone());
        let title = match &self.download {
            Some(name) => format!("Downloading from \"{room}\": {name}"),
            None => format!("Uploading to \"{room}\""),
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(title);
            match &self.status {
                Status::Running(task) => {
                    if ui.button("Cancel").clicked() {
                        task.abort();
                    }
                }
                Status::Done => {
                    ui.label("Done");
                }
                Status::Cancelled => {
                    ui.weak("Cancelled");
                }
                Status::Failed(err) => {
                    ui.colored_label(ui.visuals().error_fg_color, format!("Error: {err}"));
                }
            }
        });
        if let Some(path) = &p.path {
            ui.small(path.display().to_string());
        }
        if self.running() {
            if p.total > 0 {
                ui.add(
                    egui::ProgressBar::new(p.done as f32 / p.total as f32).text(format!(
                        "{} of {}",
                        size(p.done),
                        size(p.total)
                    )),
                );
            } else if p.path.is_none() {
                ui.weak("Choosing file…");
            } else {
                ui.weak("Preparing transfer…");
            }
        }
    }
}

impl Files {
    pub(super) fn open(&mut self, channel: u32) {
        self.channel = Some(channel);
        self.delete = None;
        self.refresh.insert(channel);
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        s: &State,
        transfers: Transfers,
        send: &mut dyn FnMut(ClientPacket),
    ) {
        for job in &mut self.jobs {
            job.poll(&mut self.refresh);
        }
        if let Some(channel) = self.channel {
            let mut open = true;
            egui::Window::new("Channel Files")
                .id(egui::Id::new(("files", s.session)))
                .open(&mut open)
                .default_width(540.0)
                .min_width(340.0)
                .vscroll(true)
                .show(ctx, |ui| {
                    if let Some(room) = s.channels.get(&channel) {
                        ui.heading(&room.name);
                        self.catalog(ui, s, channel, transfers, send);
                    } else {
                        ui.label("Channel is no longer available.");
                    }
                    super::section(ui, "All Channel Transfers");
                    ui.horizontal_wrapped(|ui| {
                        if self.jobs.iter().any(|j| !j.running())
                            && ui.button("Clear completed").clicked()
                        {
                            self.jobs.retain(Job::running);
                        }
                    });
                    if self.jobs.is_empty() {
                        ui.weak("No transfers yet.");
                    }
                    for job in self.jobs.iter().rev() {
                        ui.separator();
                        job.row(ui, s);
                    }
                });
            if !open {
                self.channel = None;
            }
        }
        if self.jobs.iter().any(Job::running) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        for channel in std::mem::take(&mut self.refresh) {
            if s.channels.contains_key(&channel) {
                send(ClientPacket::ListFiles(channel));
            }
        }
    }

    fn catalog(
        &mut self,
        ui: &mut egui::Ui,
        s: &State,
        channel: u32,
        transfers: Transfers,
        send: &mut dyn FnMut(ClientPacket),
    ) {
        let files = s.files.get(&channel).map(Vec::as_slice).unwrap_or_default();
        let available = !self
            .jobs
            .iter()
            .any(|j| j.running() && j.progress.borrow().path.is_none());
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(available, egui::Button::new("Upload file…"))
                .clicked()
            {
                self.jobs.push(Job::start(channel, None, transfers.clone()));
            }
            if ui.button("Refresh").clicked() {
                self.delete = None;
                self.refresh.insert(channel);
            }
            ui.label(format!("Files: {}", files.len()));
        });
        ui.add_space(4.);
        ui.label("Choose a new filename when downloading. Existing files are not overwritten.");
        egui::ScrollArea::vertical()
            .id_salt(("catalog", channel))
            .max_height(280.0)
            .show(ui, |ui| {
                if files.is_empty() {
                    ui.weak("No files to display.");
                }
                for file in files {
                    ui.push_id(file.id, |ui| {
                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&file.name);
                            ui.colored_label(
                                super::DIM,
                                egui::RichText::new(size(file.size)).monospace(),
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            if self.delete == Some(file.id) {
                                ui.label("Delete file from channel?");
                                if ui.button("Yes, delete").clicked() {
                                    send(ClientPacket::DeleteFile(channel, file.id));
                                    self.refresh.insert(channel);
                                    self.delete = None;
                                }
                                if ui.button("Cancel").clicked() {
                                    self.delete = None;
                                }
                            } else {
                                if ui
                                    .add_enabled(available, egui::Button::new("Download…"))
                                    .clicked()
                                {
                                    self.jobs.push(Job::start(
                                        channel,
                                        Some(file.clone()),
                                        transfers.clone(),
                                    ));
                                }
                                if ui.button("Delete…").clicked() {
                                    self.delete = Some(file.id);
                                }
                            }
                        });
                    });
                }
            });
    }
}

fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if value < 1024.0 {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} PiB")
}
