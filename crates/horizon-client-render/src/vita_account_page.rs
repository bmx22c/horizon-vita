//! The PS Vita's account page: what the LiveArea's account button opens. It comes up before the
//! game loads anything (`entry::prepare`), drawn by the CPU into one framebuffer
//! (`horizon_vita_gxm::page`) in Horizon's own typefaces (`horizon_theme::fonts`), so it shows in
//! about a second where the game takes minutes, and quits when closed. One button: Sign In while
//! no account is kept, Sign Out while one is; signing in shows the code to enter on a phone or
//! computer (`msa`). Signed in, a second button opens the game files view: the download of
//! Minecraft's own files from Mojang (`game_files`), with its progress.
//!
//! The drawing builds everywhere, so its layout is tested on a computer; showing it is the
//! Vita's alone.
#![cfg_attr(not(target_os = "vita"), allow(dead_code))]

use crate::game_files::{self, Stage, State};
use crate::msa::Status;
use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};

const WIDTH: usize = 960;
const HEIGHT: usize = 544;

/// `0xAABBGGRR` from RGB, as the display reads it.
const fn rgb(c: u32) -> u32 {
    0xFF00_0000 | (c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16 & 0xFF)
}

const BACKGROUND: u32 = rgb(0x12141C);
const CARD: u32 = rgb(0x1C1F2B);
const ACCENT: u32 = rgb(0x6B4BFF);
const ACCENT_DIM: u32 = rgb(0x3A2F78);
const SOFT: u32 = rgb(0xA9A9FF);
const WHITE: u32 = rgb(0xFFFFFF);
const GREY: u32 = rgb(0x9AA0B4);
const RED: u32 = rgb(0xFF6B6B);
const GREEN: u32 = rgb(0x6BE08A);
const YELLOW: u32 = rgb(0xFFE36B);

/// The main button's and the Close button's places, and the two buttons side by side signed in.
const BUTTON: Rect = Rect {
    x: (WIDTH as i32 - 300) / 2,
    y: 412,
    w: 300,
    h: 56,
};
const CLOSE: Rect = Rect {
    x: (WIDTH as i32 - 160) / 2,
    y: 480,
    w: 160,
    h: 40,
};
const LEFT: Rect = Rect {
    x: WIDTH as i32 / 2 - 10 - 270,
    y: 412,
    w: 270,
    h: 56,
};
const RIGHT: Rect = Rect {
    x: WIDTH as i32 / 2 + 10,
    y: 412,
    w: 270,
    h: 56,
};
/// The card the page's text sits in.
const CARD_RECT: Rect = Rect {
    x: 150,
    y: 140,
    w: WIDTH as i32 - 300,
    h: 256,
};

#[derive(Clone, Copy)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn contains(self, (x, y): (i32, i32)) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

struct Canvas<'a> {
    pixels: &'a mut [u32],
}

impl Canvas<'_> {
    fn fill(&mut self, color: u32) {
        self.pixels.fill(color);
    }

    /// A rectangle with rounded corners of `radius`.
    fn rounded(&mut self, r: Rect, radius: i32, color: u32) {
        for y in r.y.max(0)..(r.y + r.h).min(HEIGHT as i32) {
            for x in r.x.max(0)..(r.x + r.w).min(WIDTH as i32) {
                let dx = (r.x + radius - x).max(x - (r.x + r.w - 1 - radius)).max(0);
                let dy = (r.y + radius - y).max(y - (r.y + r.h - 1 - radius)).max(0);
                if dx * dx + dy * dy <= radius * radius {
                    self.pixels[y as usize * WIDTH + x as usize] = color;
                }
            }
        }
    }

    fn blend(&mut self, x: i32, y: i32, color: u32, coverage: f32) {
        if x < 0 || y < 0 || x >= WIDTH as i32 || y >= HEIGHT as i32 || coverage <= 0.0 {
            return;
        }
        let at = &mut self.pixels[y as usize * WIDTH + x as usize];
        let a = coverage.min(1.0);
        let mix = |shift: u32| {
            let (s, d) = ((color >> shift & 0xFF) as f32, (*at >> shift & 0xFF) as f32);
            ((s * a + d * (1.0 - a)).round() as u32) << shift
        };
        *at = 0xFF00_0000 | mix(16) | mix(8) | mix(0);
    }
}

/// Text in one face and size.
struct Face<'f> {
    font: FontRef<'f>,
    scale: PxScale,
}

impl Face<'_> {
    fn width(&self, text: &str) -> f32 {
        let scaled = self.font.as_scaled(self.scale);
        let mut width = 0.0;
        let mut last = None;
        for c in text.chars() {
            let id = scaled.glyph_id(c);
            if let Some(previous) = last {
                width += scaled.kern(previous, id);
            }
            width += scaled.h_advance(id);
            last = Some(id);
        }
        width
    }

    /// Draws `text` with its top at `top`, centred on the screen.
    fn centred(&self, canvas: &mut Canvas<'_>, text: &str, top: i32, color: u32) {
        let x = (WIDTH as f32 - self.width(text)) / 2.0;
        self.draw(canvas, text, x, top, color);
    }

    fn draw(&self, canvas: &mut Canvas<'_>, text: &str, mut x: f32, top: i32, color: u32) {
        let scaled = self.font.as_scaled(self.scale);
        let baseline = top as f32 + scaled.ascent();
        let mut last = None;
        for c in text.chars() {
            let id = scaled.glyph_id(c);
            if let Some(previous) = last {
                x += scaled.kern(previous, id);
            }
            let glyph = id.with_scale_and_position(self.scale, point(x, baseline));
            if let Some(outline) = self.font.outline_glyph(glyph) {
                let bounds = outline.px_bounds();
                outline.draw(|gx, gy, coverage| {
                    canvas.blend(
                        bounds.min.x as i32 + gx as i32,
                        bounds.min.y as i32 + gy as i32,
                        color,
                        coverage,
                    );
                });
            }
            x += scaled.h_advance(id);
            last = Some(id);
        }
    }

    /// `text` broken into lines no wider than `width`, at spaces.
    fn wrap(&self, text: &str, width: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        for word in text.split_whitespace() {
            let candidate = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if self.width(&candidate) > width && !line.is_empty() {
                lines.push(std::mem::replace(&mut line, word.to_owned()));
            } else {
                line = candidate;
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        lines
    }
}

/// Which view the page shows.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Account,
    Files,
}

/// What the page shows: the key it is drawn for (redrawn when it changes).
#[derive(Clone, PartialEq, Debug)]
struct View {
    mode: Mode,
    signed_in: Option<String>,
    status: Status,
    files: Files,
    /// The button the D-pad is on, of two side by side (0 the left).
    focus: usize,
}

/// The game files view's facts.
#[derive(Clone, PartialEq, Debug)]
struct Files {
    version: String,
    state: State,
    /// A download already put the files here.
    here: bool,
    /// The files only a computer makes (sent by Horizon Vita Sender) are missing.
    from_computer: bool,
    /// Cancel was pressed and the download hasn't stopped yet.
    stopping: bool,
    /// Download was pressed with no internet connection.
    offline: bool,
}

struct Faces<'f> {
    title: Face<'f>,
    heading: Face<'f>,
    body: Face<'f>,
    code: Face<'f>,
    button: Face<'f>,
    small: Face<'f>,
}

impl<'f> Faces<'f> {
    fn new() -> Self {
        let face = |bytes: &'static [u8], size: f32| Face {
            font: FontRef::try_from_slice(bytes).expect("a bundled font"),
            scale: PxScale::from(size),
        };
        let semibold = horizon_theme::fonts::BRICOLAGE_SEMIBOLD;
        Faces {
            title: face(horizon_theme::fonts::PIXEL_BOLD, 48.0),
            heading: face(semibold, 30.0),
            body: face(horizon_theme::fonts::BRICOLAGE_MEDIUM, 24.0),
            code: face(horizon_theme::fonts::GEIST_MONO, 52.0),
            button: face(semibold, 26.0),
            small: face(horizon_theme::fonts::BRICOLAGE_MEDIUM, 20.0),
        }
    }
}

fn line_height(face: &Face<'_>) -> i32 {
    face.font.as_scaled(face.scale).height().ceil() as i32 + 6
}

/// A card line: text, face, colour; a progress bar where the text is none.
type Line<'a> = (Option<String>, &'a Face<'a>, u32);

/// A button: where, its label, whether it can be pressed, whether the D-pad is on it.
struct Button {
    rect: Rect,
    label: String,
    live: bool,
    focused: bool,
}

/// The buttons `view` shows above Close/Back, left to right.
fn buttons(view: &View) -> Vec<Button> {
    let tr = crate::lang::get;
    let one = |label: String, live: bool| {
        vec![Button {
            rect: BUTTON,
            label,
            live,
            focused: true,
        }]
    };
    match view.mode {
        Mode::Account => match &view.status {
            Status::Starting | Status::Code { .. } | Status::Working(_) => {
                one(tr("Waiting…"), false)
            }
            Status::Failed(_) => one(tr("Try Again"), true),
            _ if view.signed_in.is_some() => {
                let files = match &view.files.state {
                    state @ State::Running { .. } => format!(
                        "{} {}%",
                        tr("Game Files"),
                        (state.fraction() * 100.0) as u32
                    ),
                    _ => tr("Game Files"),
                };
                vec![
                    Button {
                        rect: LEFT,
                        label: tr("Sign Out"),
                        live: true,
                        focused: view.focus == 0,
                    },
                    Button {
                        rect: RIGHT,
                        label: files,
                        live: true,
                        focused: view.focus == 1,
                    },
                ]
            }
            _ => one(tr("Sign In"), true),
        },
        Mode::Files => match &view.files.state {
            State::Running { .. } if view.files.stopping => one(tr("Stopping…"), false),
            State::Running { .. } => one(tr("Cancel"), true),
            State::Done => one(tr("Done"), true),
            _ if view.files.here && view.files.from_computer && !view.files.offline => {
                one(tr("Find My Computer"), true)
            }
            // Where the files come from: all from the computer, or Mojang's from Mojang.
            _ => vec![
                Button {
                    rect: LEFT,
                    label: tr("From Computer"),
                    live: true,
                    focused: view.focus == 0,
                },
                Button {
                    rect: RIGHT,
                    label: tr("From Mojang"),
                    live: true,
                    focused: view.focus == 1,
                },
            ],
        },
    }
}

/// `text` cut at its start to fit `width`, an ellipsis in front.
fn fit_end(face: &Face<'_>, text: &str, width: f32) -> String {
    if face.width(text) <= width {
        return text.to_owned();
    }
    let mut rest = text;
    while !rest.is_empty() && face.width(&format!("…{rest}")) > width {
        let mut chars = rest.chars();
        chars.next();
        rest = chars.as_str();
    }
    format!("…{rest}")
}

/// The card's lines for `view`.
fn card_lines<'a>(faces: &'a Faces<'a>, view: &View) -> Vec<Line<'a>> {
    let tr = crate::lang::get;
    let wrap_width = CARD_RECT.w as f32 - 60.0;
    let mut lines: Vec<Line<'a>> = Vec::new();
    let body = |lines: &mut Vec<Line<'a>>, text: &str, color: u32| {
        for line in faces.body.wrap(text, wrap_width) {
            lines.push((Some(line), &faces.body, color));
        }
    };
    let one = |lines: &mut Vec<Line<'a>>, text: String, face: &'a Face<'a>, color: u32| {
        lines.push((Some(text), face, color));
    };
    if view.mode == Mode::Files {
        let files = &view.files;
        let v = files.version.as_str();
        let kept = tr("The files already here are kept: taking them again fetches the rest.");
        let send = tr("On your computer, open Horizon Vita Sender. Keep both on the same Wi-Fi.");
        match &files.state {
            State::Running {
                stage: Stage::Searching,
                item,
                ..
            } => {
                one(
                    &mut lines,
                    tr(Stage::Searching.label()),
                    &faces.heading,
                    WHITE,
                );
                body(&mut lines, &send, GREY);
                if !item.is_empty() {
                    body(&mut lines, item, YELLOW);
                }
            }
            State::Running {
                stage,
                done,
                total,
                bytes,
                item,
            } => {
                one(&mut lines, tr(stage.label()), &faces.body, WHITE);
                lines.push((None, &faces.body, ACCENT));
                one(
                    &mut lines,
                    format!("{}%", (files.state.fraction() * 100.0) as u32),
                    &faces.heading,
                    WHITE,
                );
                let count = match (*stage, *bytes) {
                    (Stage::Version | Stage::Index, _) => String::new(),
                    (_, true) => crate::lang::tr(
                        "%s of %s MB",
                        &[
                            &format!("{:.1}", *done as f64 / 1e6),
                            &format!("{:.1}", *total as f64 / 1e6),
                        ],
                    ),
                    (_, false) => crate::lang::tr("%s of %s files", &[done, total]),
                };
                if !count.is_empty() {
                    one(&mut lines, count, &faces.small, GREY);
                }
                if !item.is_empty() {
                    one(
                        &mut lines,
                        fit_end(&faces.small, item, wrap_width),
                        &faces.small,
                        GREY,
                    );
                }
            }
            State::Done if files.from_computer => {
                body(
                    &mut lines,
                    &crate::lang::tr("Minecraft %s's files are ready.", &[&v]),
                    GREEN,
                );
                body(&mut lines, &send, GREY);
            }
            State::Done => {
                body(
                    &mut lines,
                    &tr("Everything Horizon needs is on this memory card."),
                    GREEN,
                );
                body(&mut lines, &tr("Start Horizon to play."), GREY);
            }
            State::Cancelled => {
                body(&mut lines, &tr("Download stopped."), WHITE);
                body(&mut lines, &kept, GREY);
            }
            State::Failed(message) => {
                body(&mut lines, message, RED);
                body(&mut lines, &kept, GREY);
            }
            State::Idle if files.offline => body(
                &mut lines,
                &tr(
                    "This PS Vita isn't connected to the internet. Connect to Wi-Fi in Settings, then try again.",
                ),
                RED,
            ),
            State::Idle if files.here && files.from_computer => {
                body(
                    &mut lines,
                    &crate::lang::tr("Minecraft %s's files are on this memory card.", &[&v]),
                    GREEN,
                );
                body(&mut lines, &send, GREY);
            }
            State::Idle if files.here => {
                body(
                    &mut lines,
                    &tr("Everything Horizon needs is on this memory card."),
                    GREEN,
                );
                body(
                    &mut lines,
                    &tr("Taking the files again fetches any that are missing or damaged."),
                    GREY,
                );
            }
            State::Idle => {
                body(
                    &mut lines,
                    &tr("From Computer: everything from Horizon Vita Sender on your computer."),
                    WHITE,
                );
                body(
                    &mut lines,
                    &crate::lang::tr(
                        "From Mojang: Minecraft %s with your account, the rest from your computer.",
                        &[&v],
                    ),
                    WHITE,
                );
                body(
                    &mut lines,
                    &tr(
                        "About 700 MB. Keep the PS Vita charged and on the same Wi-Fi as your computer.",
                    ),
                    GREY,
                );
            }
        }
        return lines;
    }
    match &view.status {
        Status::Starting => body(
            &mut lines,
            &tr("Asking Microsoft for a sign-in code…"),
            WHITE,
        ),
        Status::Code { code, uri } => {
            body(&mut lines, &tr("On a phone or computer, open"), WHITE);
            one(
                &mut lines,
                uri.trim_start_matches("https://").to_owned(),
                &faces.heading,
                SOFT,
            );
            body(&mut lines, &tr("and enter this code:"), WHITE);
            one(&mut lines, code.clone(), &faces.code, YELLOW);
        }
        Status::Working(key) => body(&mut lines, &tr(key), WHITE),
        Status::Failed(message) => body(&mut lines, message, RED),
        Status::Done(_) | Status::SignedOut | Status::Idle => {
            match (&view.signed_in, &view.status) {
                (Some(name), Status::Done(_)) => {
                    body(&mut lines, &tr("Signed in."), GREEN);
                    one(&mut lines, name.clone(), &faces.heading, WHITE);
                    body(
                        &mut lines,
                        &tr("Start Horizon to play online with this account."),
                        GREY,
                    );
                }
                (Some(name), _) => {
                    body(&mut lines, &tr("Signed in as"), GREY);
                    one(&mut lines, name.clone(), &faces.heading, WHITE);
                }
                (None, Status::SignedOut) => {
                    body(&mut lines, &tr("Signed out."), GREEN);
                    body(&mut lines, &tr("Horizon plays offline from now on."), GREY);
                }
                (None, _) => {
                    body(&mut lines, &tr("You're not signed in."), WHITE);
                    body(
                        &mut lines,
                        &tr(
                            "Sign in with the Microsoft account that owns Minecraft: Java Edition to play on online servers.",
                        ),
                        GREY,
                    );
                }
            }
        }
    }
    lines
}

/// The progress bar's height in the card.
const BAR: i32 = 18;

fn draw(canvas: &mut Canvas<'_>, faces: &Faces<'_>, view: &View) {
    let tr = crate::lang::get;
    canvas.fill(BACKGROUND);
    faces.title.centred(canvas, "HORIZON", 34, WHITE);
    let heading = match view.mode {
        Mode::Account => tr("Microsoft account"),
        Mode::Files => crate::lang::tr("Minecraft %s files", &[&view.files.version]),
    };
    faces.heading.centred(canvas, &heading, 92, SOFT);
    canvas.rounded(CARD_RECT, 18, CARD);
    // The lines centred in the card, top to bottom.
    let lines = card_lines(faces, view);
    let height = |(text, face, _): &Line<'_>| match text {
        Some(_) => line_height(face),
        None => BAR + 14,
    };
    let total: i32 = lines.iter().map(height).sum();
    let mut top = CARD_RECT.y + (CARD_RECT.h - total) / 2;
    for line in &lines {
        match &line.0 {
            Some(text) => line.1.centred(canvas, text, top, line.2),
            None => {
                let track = Rect {
                    x: CARD_RECT.x + 40,
                    y: top + 7,
                    w: CARD_RECT.w - 80,
                    h: BAR,
                };
                canvas.rounded(track, BAR / 2, ACCENT_DIM);
                let filled = (track.w as f32 * view.files.state.fraction()) as i32;
                canvas.rounded(
                    Rect {
                        w: filled.max(BAR),
                        ..track
                    },
                    BAR / 2,
                    ACCENT,
                );
            }
        }
        top += height(line);
    }
    let shown = buttons(view);
    for button in &shown {
        let fill = if button.live && button.focused {
            ACCENT
        } else {
            ACCENT_DIM
        };
        canvas.rounded(button.rect, 14, fill);
        let text_top = button.rect.y + (button.rect.h - line_height(&faces.button) + 6) / 2;
        let label = fit_end(&faces.button, &button.label, button.rect.w as f32 - 24.0);
        let x = button.rect.x as f32 + (button.rect.w as f32 - faces.button.width(&label)) / 2.0;
        faces.button.draw(
            canvas,
            &label,
            x,
            text_top,
            if button.live { WHITE } else { GREY },
        );
    }
    canvas.rounded(CLOSE, 12, CARD);
    let text_top = CLOSE.y + (CLOSE.h - line_height(&faces.small) + 6) / 2;
    let close = match view.mode {
        Mode::Account => tr("Close"),
        Mode::Files => tr("Back"),
    };
    faces.small.centred(canvas, &close, text_top, WHITE);
    let hint = match (view.mode, shown.len()) {
        (Mode::Files, _) if matches!(view.files.state, State::Running { .. }) => {
            tr("X: select   O: back (the download goes on)")
        }
        (Mode::Files, 2) => tr("X: select   ←→: choose   O: back"),
        (Mode::Files, _) => tr("X: select   O: back"),
        (_, 2) => tr("X: select   ←→: choose   O: close"),
        _ => tr("X: select   O: close"),
    };
    faces
        .small
        .draw(canvas, &hint, 16.0, HEIGHT as i32 - 30, GREY);
}

/// The game folder: the working directory (`ux0:/data/horizon/`).
fn game_dir() -> std::path::PathBuf {
    std::path::PathBuf::new()
}

fn files_now(stopping: bool, offline: bool) -> Files {
    let dir = game_dir();
    let state = game_files::state();
    Files {
        version: game_files::version(),
        here: game_files::downloaded(&dir),
        from_computer: game_files::missing_from_computer(&dir),
        stopping: stopping && matches!(state, State::Running { .. }),
        offline,
        state,
    }
}

/// The account page's network pool: 4 MiB (newlib's own is 140 KiB).
#[cfg(target_os = "vita")]
const NET_POOL: u32 = 4 << 20;

/// Shows the page until it is closed. Returns at once where the display or the console's ID
/// can't be had.
#[cfg(target_os = "vita")]
pub fn run() {
    use crate::msa;
    use horizon_vita_gxm::page::{Input, Page};
    const _: () = assert!(horizon_vita_gxm::page::WIDTH == WIDTH);
    const _: () = assert!(horizon_vita_gxm::page::HEIGHT == HEIGHT);
    let Some(secret) = horizon_threads::vita_console_id() else {
        return;
    };
    let Some(mut page) = Page::new() else {
        return;
    };
    // Downloads of tens of MB, from Mojang or the computer: a network pool that holds them.
    let started = horizon_threads::vita_net_start(NET_POOL);
    horizon_threads::startup_trace(&format!(
        "network pool: {} MiB ({})",
        NET_POOL >> 20,
        if started {
            "started here"
        } else {
            "already started"
        }
    ));
    let faces = Faces::new();
    let dir = game_dir();
    let mut signed_in = msa::load(&dir, &secret).map(|stored| stored.name);
    livearea_label(signed_in.is_some());
    let mut shown: Option<View> = None;
    let mut mode = Mode::Account;
    let mut focus = 0;
    // Sign In pressed with no internet connection: said so, until it is pressed again.
    let mut offline = false;
    let mut files_offline = false;
    let mut stopping = false;
    let mut files = files_now(false, false);
    let mut frame: u32 = 0;
    loop {
        frame = frame.wrapping_add(1);
        let status = msa::status().0;
        if let Status::Done(name) = &status
            && signed_in.as_ref() != Some(name)
        {
            signed_in = Some(name.clone());
            livearea_label(true);
        }
        // The download's progress, a few times a second: each redraw is the whole screen.
        if frame % 8 == 0 {
            files = files_now(stopping, files_offline);
            if game_files::running() && frame % 240 == 0 {
                horizon_threads::vita_keep_awake();
            }
        }
        let view = View {
            mode,
            signed_in: signed_in.clone(),
            status: if offline && matches!(status, Status::Idle | Status::Failed(_)) {
                Status::Failed(crate::lang::get(
                    "This PS Vita isn't connected to the internet. Connect to Wi-Fi in Settings, then try again.",
                ))
            } else {
                status
            },
            files: files.clone(),
            focus,
        };
        if shown.as_ref() != Some(&view) {
            draw(
                &mut Canvas {
                    pixels: page.pixels(),
                },
                &faces,
                &view,
            );
            page.present();
            shown = Some(view.clone());
        }
        let Input {
            cross,
            circle,
            left,
            right,
            tap,
        } = page.input();
        let shown_buttons = buttons(&view);
        if shown_buttons.len() == 2 {
            if left {
                focus = 0;
            }
            if right {
                focus = 1;
            }
        }
        let back = circle || tap.is_some_and(|at| CLOSE.contains(at));
        if back && mode == Mode::Files {
            mode = Mode::Account;
            // Back on Game Files, where the player came from.
            focus = 1;
            continue;
        }
        if back {
            log::info!(
                "Horizon: account page closed ({})",
                if circle { "circle" } else { "tap" }
            );
            horizon_threads::startup_trace(&format!(
                "account page closed by {}",
                if circle {
                    "circle".to_owned()
                } else {
                    format!("a tap at {tap:?}")
                }
            ));
            // Closing quits: a download under way stops, keeping what it finished.
            game_files::cancel();
            break;
        }
        let pressed = shown_buttons.iter().position(|b| {
            b.live && ((cross && b.focused) || tap.is_some_and(|at| b.rect.contains(at)))
        });
        let Some(pressed) = pressed else {
            page.wait();
            continue;
        };
        if shown_buttons.len() == 2 {
            focus = pressed;
        }
        match mode {
            Mode::Files => match files.state {
                State::Running { .. } => {
                    game_files::cancel();
                    stopping = true;
                }
                State::Done => mode = Mode::Account,
                _ => {
                    stopping = false;
                    if horizon_threads::vita_internet_connected() == Some(false) {
                        files_offline = true;
                    } else {
                        files_offline = false;
                        let job = match (shown_buttons.len(), pressed) {
                            (2, 0) => game_files::Job::AllFromComputer,
                            (2, _) => game_files::Job::Everything,
                            _ => game_files::job_for(&dir),
                        };
                        game_files::start(dir.clone(), job);
                    }
                }
            },
            Mode::Account if shown_buttons.len() == 2 && pressed == 1 => {
                mode = Mode::Files;
                // From Computer first: it needs no download from Mojang.
                focus = 0;
                // Mojang's files here, the computer's not: listen for the computer at once.
                if !game_files::running()
                    && game_files::job_for(&dir) == game_files::Job::FromComputer
                    && matches!(game_files::state(), State::Idle | State::Done)
                {
                    game_files::start(dir.clone(), game_files::Job::FromComputer);
                }
                files_offline = false;
            }
            Mode::Account => {
                if signed_in.is_some() {
                    game_files::cancel();
                    msa::sign_out(&dir);
                    signed_in = None;
                    focus = 0;
                    livearea_label(false);
                } else if horizon_threads::vita_internet_connected() == Some(false) {
                    offline = true;
                    shown = None;
                } else {
                    offline = false;
                    msa::start_sign_in(dir.clone(), secret.clone(), |_| {});
                }
            }
        }
        files = files_now(stopping, files_offline);
        page.wait();
    }
}

/// Sets the LiveArea button to "Sign Out" or "Sign In" (`sceLiveAreaUpdateFrameSync`), on a
/// thread (the update waits on the shell); it reads "Account" as installed and wherever the
/// update is refused.
#[cfg(target_os = "vita")]
pub fn livearea_label(signed_in: bool) {
    let image = if signed_in {
        "signout.png"
    } else {
        "signin.png"
    };
    let xml = format!(
        r#"<frame id="frame3"><liveitem><target>psla:-account</target><image valign="bottom" origin="frame" align="left" image-align="left" image-valign="bottom" width="200" height="62" x="-209">{image}</image></liveitem></frame>"#
    );
    let _ = std::thread::Builder::new()
        .name("LiveArea".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let result =
                horizon_threads::vita_update_livearea(&xml, "app0:sce_sys/livearea/contents/");
            log::info!(
                "Horizon: LiveArea button set to {image}: {:#010x}",
                result.unwrap_or(0) as u32
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every view the page can show, signed in or not, the download at each stage and end.
    fn views() -> Vec<View> {
        let files = |state: State, here: bool, from_computer: bool| Files {
            version: "26.3".into(),
            state,
            here,
            from_computer,
            stopping: false,
            offline: false,
        };
        let running = |stage: Stage, done: u64, total: u64, bytes: bool| State::Running {
            stage,
            done,
            total,
            bytes,
            item: "minecraft/sounds/ambient/underwater/additions/animal2.ogg".into(),
        };
        let mut views = Vec::new();
        let account = |signed_in: Option<&str>, status: Status, files: Files| View {
            mode: Mode::Account,
            signed_in: signed_in.map(str::to_owned),
            status,
            files,
            focus: 1,
        };
        let idle = files(State::Idle, false, false);
        views.push(account(None, Status::Idle, idle.clone()));
        views.push(account(
            None,
            Status::Code {
                code: "ABCD1234".into(),
                uri: "https://www.microsoft.com/link".into(),
            },
            idle.clone(),
        ));
        views.push(account(Some("bmx22c"), Status::Idle, idle.clone()));
        views.push(account(
            Some("bmx22c"),
            Status::Idle,
            files(
                running(Stage::Assets, 120_000_000, 470_000_000, true),
                false,
                false,
            ),
        ));
        for state in [
            State::Idle,
            running(Stage::Version, 0, 1, false),
            running(Stage::Game, 12_300_000, 41_483_720, true),
            running(Stage::Unpack, 1_234, 21_489, false),
            running(Stage::Check, 812, 5_119, false),
            running(Stage::Assets, 120_000_000, 470_000_000, true),
            State::Running {
                stage: Stage::Searching,
                done: 0,
                total: 0,
                bytes: false,
                item: String::new(),
            },
            State::Running {
                stage: Stage::Searching,
                done: 0,
                total: 0,
                bytes: false,
                item: "The computer at 192.168.1.20 sends Minecraft 26.2: this PS Vita needs 26.3."
                    .into(),
            },
            running(Stage::Receive, 54_000_000, 130_357_385, true),
            State::Done,
            State::Cancelled,
            State::Failed(
                "Could not reach Mojang's servers. (Dns Failed: resolve dns name 'piston-meta.mojang.com:443')"
                    .into(),
            ),
        ] {
            for (here, from_computer) in [(false, false), (true, true)] {
                views.push(View {
                    mode: Mode::Files,
                    files: files(state.clone(), here, from_computer),
                    ..account(Some("bmx22c"), Status::Idle, idle.clone())
                });
            }
        }
        views
    }

    #[test]
    fn every_view_fits_its_card_and_buttons() {
        let faces = Faces::new();
        let mut pixels = vec![0u32; WIDTH * HEIGHT];
        let snapshots = std::env::var_os("HORIZON_PAGE_SNAPSHOTS");
        for (n, view) in views().iter().enumerate() {
            let lines = card_lines(&faces, view);
            let height: i32 = lines
                .iter()
                .map(|(text, face, _)| match text {
                    Some(_) => line_height(face),
                    None => BAR + 14,
                })
                .sum();
            assert!(
                height <= CARD_RECT.h - 16,
                "view {n} is {height} px tall: {view:?}"
            );
            for (text, face, _) in &lines {
                if let Some(text) = text {
                    assert!(
                        face.width(text) <= CARD_RECT.w as f32 - 40.0,
                        "{text:?} is wider than the card"
                    );
                }
            }
            for button in buttons(view) {
                assert!(
                    faces.button.width(&button.label) <= button.rect.w as f32 - 24.0,
                    "{:?} is wider than its button",
                    button.label
                );
            }
            draw(
                &mut Canvas {
                    pixels: &mut pixels,
                },
                &faces,
                view,
            );
            if let Some(dir) = &snapshots {
                let path = std::path::Path::new(dir).join(format!("page-{n:02}.png"));
                let file = std::fs::File::create(path).unwrap();
                let mut encoder = png::Encoder::new(file, WIDTH as u32, HEIGHT as u32);
                encoder.set_color(png::ColorType::Rgba);
                let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
                encoder
                    .write_header()
                    .unwrap()
                    .write_image_data(&bytes)
                    .unwrap();
            }
        }
    }
}
