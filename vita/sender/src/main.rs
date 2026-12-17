//! Horizon Vita Sender: a window that sends this computer's prepared Horizon files to a PS Vita
//! over Wi-Fi, for as long as it is open. The player opens it and, on the console, Horizon's Game
//! Files; nothing to type or choose. See `send.rs` for what goes and how.
//!
//! The files are found where the Horizon launcher keeps them (`find.rs`); a folder given on the
//! command line, or dropped on the program, is used instead.
//!
//! The same files can go over USB instead (`usb.rs`): the player opens the memory card on this
//! computer (VitaShell's USB mode, or a card reader), chooses it, and the sender copies them.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod find;
mod send;
mod text;
mod usb;

use eframe::egui::{self, Color32, RichText};
use send::{Sender, Status};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};
use text::{tr, trf};
use usb::{Copy, CopyStatus};

const ACCENT: Color32 = Color32::from_rgb(0x5b, 0x9d, 0xff);
const GOOD: Color32 = Color32::from_rgb(0x6c, 0xd0, 0x8a);
const BAD: Color32 = Color32::from_rgb(0xff, 0x7a, 0x6e);

struct App {
    version: String,
    given: Option<PathBuf>,
    /// The folder being sent and its sending, or None when no prepared files were found.
    sending: Option<(PathBuf, Sender)>,
    /// A copy to a memory card over USB, while it runs and after.
    copy: Option<Copy>,
    /// The folder dialog's answer, while it is open.
    picking: Option<Receiver<Option<PathBuf>>>,
    /// A chosen folder that isn't a memory card's top, waiting for the player to say go.
    confirm: Option<PathBuf>,
    /// The memory cards open on this computer, and when they were last looked for.
    cards: Vec<PathBuf>,
    cards_looked: Option<Instant>,
}

impl App {
    fn new() -> App {
        let mut app = App {
            version: find::game_version(),
            given: find::given(),
            sending: None,
            copy: None,
            picking: None,
            confirm: None,
            cards: Vec::new(),
            cards_looked: None,
        };
        app.look();
        app
    }

    /// Starts copying to the memory card at `card`.
    fn copy_to(&mut self, card: PathBuf) {
        self.confirm = None;
        if let Some((dir, _)) = &self.sending {
            self.copy = Some(Copy::start(dir.clone(), card));
        }
    }

    /// Opens the folder dialog on a thread of its own; its answer comes in `picking`.
    fn pick(&mut self) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let chosen = rfd::FileDialog::new()
                .set_title(tr("Choose the PS Vita's memory card"))
                .pick_folder();
            let _ = tx.send(chosen);
        });
        self.picking = Some(rx);
    }

    /// The folder dialog's answer, once it has one: a memory card's top is copied to at once,
    /// another folder after the player says so.
    fn picked(&mut self) {
        let Some(answer) = self.picking.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        self.picking = None;
        if let Some(chosen) = answer {
            let card = usb::card_of(&chosen);
            if usb::looks_like_card(&card) {
                self.copy_to(card);
            } else {
                self.confirm = Some(card);
            }
        }
    }

    /// The USB part of the window.
    fn usb_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new(tr("Or copy over USB")).size(18.0).strong());
        let status = self.copy.as_ref().map(Copy::status);
        let card = self.copy.as_ref().map(|c| c.card.display().to_string());
        match (status, card) {
            (Some(CopyStatus::Checking { done, total }), _) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(trf(
                        "Looking at the files already on the memory card ({done} of {total})",
                        &[("done", &done.to_string()), ("total", &total.to_string())],
                    ));
                });
                if ui.button(tr("Stop")).clicked() {
                    self.copy = None;
                }
            }
            (Some(CopyStatus::Copying { done, total }), Some(card)) => {
                ui.label(
                    RichText::new(trf("Copying to {card}", &[("card", &card)]))
                        .size(16.0)
                        .color(ACCENT),
                );
                let fraction = if total == 0 {
                    1.0
                } else {
                    done as f32 / total as f32
                };
                ui.add(egui::ProgressBar::new(fraction).show_percentage());
                ui.label(trf(
                    "{done} of {total} MB",
                    &[("done", &mb(done)), ("total", &mb(total))],
                ));
                if ui.button(tr("Stop")).clicked() {
                    self.copy = None;
                }
            }
            (
                Some(CopyStatus::Copied {
                    written,
                    kept,
                    too_deep,
                }),
                _,
            ) => {
                ui.label(
                    RichText::new(tr("Copied. The memory card has everything it needs."))
                        .size(16.0)
                        .color(GOOD),
                );
                ui.label(trf(
                    "{written} files written, {kept} already there.",
                    &[
                        ("written", &written.to_string()),
                        ("kept", &kept.to_string()),
                    ],
                ));
                if too_deep > 0 {
                    ui.label(
                        RichText::new(trf(
                            "{count} files left out: their folders are too deep for the PS Vita.",
                            &[("count", &too_deep.to_string())],
                        ))
                        .weak(),
                    );
                }
                ui.label(tr(
                    "Eject the memory card on this computer before you leave USB mode or take the card out, then start Horizon on the PS Vita.",
                ));
                if ui.button(tr("Done")).clicked() {
                    self.copy = None;
                }
            }
            (Some(CopyStatus::Failed(error)), _) => {
                ui.label(
                    RichText::new(tr("Couldn't copy the files."))
                        .size(16.0)
                        .color(BAD),
                );
                ui.label(RichText::new(error).weak());
                if ui.button(tr("Try Again")).clicked() {
                    if let Some(card) = self.copy.take().map(|c| c.card.clone()) {
                        self.copy_to(card);
                    }
                }
            }
            (Some(CopyStatus::Copying { .. }), None) | (None, _) => {
                if let Some(folder) = self.confirm.clone() {
                    ui.label(
                        RichText::new(trf(
                            "{folder} doesn't look like the top of a PS Vita memory card (ux0:): it has no app folder.",
                            &[("folder", &folder.display().to_string())],
                        ))
                        .color(BAD),
                    );
                    ui.label(trf(
                        "The files would go into {target}.",
                        &[("target", &folder.join(usb::FOLDER).display().to_string())],
                    ));
                    ui.horizontal(|ui| {
                        if ui.button(tr("Copy There Anyway")).clicked() {
                            self.copy_to(folder);
                        }
                        if ui.button(tr("Cancel")).clicked() {
                            self.confirm = None;
                        }
                    });
                    return;
                }
                ui.label(tr(
                    "1. On the PS Vita, open VitaShell. In its settings (START), set the SELECT button to USB. Connect the USB cable and press SELECT. A card reader works too.",
                ));
                ui.label(tr(
                    "2. Choose the memory card (ux0:) here. The files go into horizon-mc-data at its top.",
                ));
                for card in self.cards.clone() {
                    let name = card.display().to_string();
                    if ui
                        .button(trf("Copy to {card}", &[("card", &name)]))
                        .clicked()
                    {
                        self.copy_to(card);
                    }
                }
                let picking = self.picking.is_some();
                if ui
                    .add_enabled(!picking, egui::Button::new(tr("Choose the Memory Card…")))
                    .clicked()
                {
                    self.pick();
                }
            }
        }
    }

    /// Looks for the prepared files and starts sending them.
    fn look(&mut self) {
        self.sending = find::find(self.given.as_deref(), &self.version)
            .map(|dir| (dir.clone(), Sender::start(dir, self.version.clone())));
    }
}

fn mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1e6)
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // The status changes on the sending's threads; the window follows it.
        ctx.request_repaint_after(Duration::from_millis(200));
        let status = self.sending.as_ref().map(|(_, s)| s.status());
        let mut look_again = false;
        let mut try_again = false;
        self.picked();
        if self.copy.is_none()
            && self
                .cards_looked
                .is_none_or(|at| at.elapsed() > Duration::from_secs(2))
        {
            self.cards = usb::cards();
            self.cards_looked = Some(Instant::now());
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.style())
                    .inner_margin(egui::Margin::symmetric(24, 20)),
            )
            .show(ctx, |ui| {
              egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(RichText::new(tr("Send to PS Vita")).size(24.0).strong());
                ui.add_space(4.0);
                match &status {
                    None => {
                        ui.label(
                            RichText::new(trf(
                                "Horizon's files for Minecraft {version} aren't on this computer yet.",
                                &[("version", &self.version)],
                            ))
                            .size(16.0)
                            .color(BAD),
                        );
                        ui.label(trf(
                            "Open the Horizon launcher, play Minecraft {version} once, then press Look Again.",
                            &[("version", &self.version)],
                        ));
                        look_again = ui.button(tr("Look Again")).clicked();
                    }
                    Some(Status::Preparing) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new(tr("Getting the files ready…")).size(16.0));
                        });
                    }
                    Some(Status::Waiting) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new(tr("Waiting for the PS Vita"))
                                    .size(16.0)
                                    .color(ACCENT),
                            );
                        });
                    }
                    Some(Status::Sending { to, done, total }) => {
                        ui.label(
                            RichText::new(trf(
                                "Sending to the PS Vita at {address}",
                                &[("address", to)],
                            ))
                            .size(16.0)
                            .color(ACCENT),
                        );
                        let fraction = if *total == 0 {
                            0.0
                        } else {
                            *done as f32 / *total as f32
                        };
                        ui.add(egui::ProgressBar::new(fraction).show_percentage());
                        ui.label(trf(
                            "{done} of {total} MB",
                            &[("done", &mb(*done)), ("total", &mb(*total))],
                        ));
                    }
                    Some(Status::Sent { .. }) => {
                        ui.label(
                            RichText::new(tr("Sent. The PS Vita has everything it needs."))
                                .size(16.0)
                                .color(GOOD),
                        );
                        ui.label(tr("Start Horizon on the PS Vita to play. You can close this window."));
                    }
                    Some(Status::Failed(error)) => {
                        ui.label(
                            RichText::new(tr("Couldn't send the files."))
                                .size(16.0)
                                .color(BAD),
                        );
                        ui.label(RichText::new(error).weak());
                        try_again = ui.button(tr("Try Again")).clicked();
                    }
                }
                if matches!(
                    status,
                    Some(Status::Waiting | Status::Preparing | Status::Sending { .. })
                ) {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.label(RichText::new(tr("On the PS Vita:")).strong());
                    ui.label(tr("1. Open Horizon's account page from its LiveArea."));
                    ui.label(tr("2. Choose Game Files."));
                    ui.label(tr("Keep this computer and the PS Vita on the same Wi-Fi."));
                    if cfg!(windows) {
                        ui.label(
                            RichText::new(tr(
                                "If Windows asks, allow Horizon Vita Sender on private networks.",
                            ))
                            .weak(),
                        );
                    }
                }
                if self.sending.is_some() {
                    ui.add_space(8.0);
                    ui.separator();
                    self.usb_ui(ui);
                }
                if let Some((dir, _)) = &self.sending {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(trf(
                            "Files for Minecraft {version} from {folder}",
                            &[
                                ("version", &self.version),
                                ("folder", &dir.display().to_string()),
                            ],
                        ))
                        .small()
                        .weak(),
                    );
                }
              });
            });
        if look_again {
            self.look();
        }
        if try_again {
            self.sending = None;
            self.look();
        }
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(tr("Horizon Vita Sender"))
            .with_app_id("horizon-vita-sender")
            .with_inner_size([560.0, 600.0])
            .with_min_inner_size([420.0, 360.0]),
        ..Default::default()
    };
    eframe::run_native(
        tr("Horizon Vita Sender"),
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(App::new()))
        }),
    )
}
