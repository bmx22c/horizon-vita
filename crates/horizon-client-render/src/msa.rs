//! Microsoft account sign-in inside the game, for the PS Vita, which has no launcher to hand it a
//! session file (`auth`, docs/microsoft-account.md). The same flow as the launcher's
//! (`launcher/src/account.rs`): the OAuth device code (the player enters a code at
//! microsoft.com/link on a phone or computer), then Xbox Live, XSTS, the Minecraft services, the
//! game ownership check and the profile.
//!
//! The account is kept in `account.dat` in the game folder: its name, UUID and Microsoft refresh
//! token, sealed (AES-256-GCM) with a key from this console's own ID, so the card read elsewhere
//! doesn't give the token away. Each start renews the session from it ([`restore`]). Tokens never
//! reach logs, errors or the screen.
//!
//! The Azure app is Horizon's (`HORIZON_MSA_CLIENT_ID` at build time, as the launcher's).

use crate::auth::AuthSession;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SCOPE: &str = "XboxLive.signin offline_access";
const MICROSOFT: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0";
const XBOX_USER: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const MINECRAFT: &str = "https://api.minecraftservices.com";
/// The stored account's file, in the game folder.
pub const ACCOUNT_FILE: &str = "account.dat";
const MAGIC: &[u8; 4] = b"HZA1";

/// Horizon's Azure app, from the build.
pub fn client_id() -> Option<&'static str> {
    option_env!("HORIZON_MSA_CLIENT_ID")
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

/// Where a sign-in stands, for the screen ([`draw`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    /// Asking Microsoft for a code.
    Starting,
    /// The player enters `code` at `uri`.
    Code {
        code: String,
        uri: String,
    },
    /// After the code: one of the services, by its message key.
    Working(&'static str),
    /// Signed in as this name.
    Done(String),
    /// The kept account was removed.
    SignedOut,
    Failed(String),
}

static STATUS: Mutex<(Status, Option<Instant>)> = Mutex::new((Status::Idle, None));

fn set_status(status: Status) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = (status, Some(Instant::now()));
}

/// The sign-in's status, and how long ago it last changed.
pub fn status() -> (Status, Duration) {
    let guard = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    (
        guard.0.clone(),
        guard.1.map_or(Duration::MAX, |at| at.elapsed()),
    )
}

/// Whether a sign-in is under way (a code shown or the services being asked).
pub fn signing_in() -> bool {
    matches!(
        status().0,
        Status::Starting | Status::Code { .. } | Status::Working(_)
    )
}

/// The account kept on the card.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Stored {
    pub name: String,
    /// The profile UUID without dashes.
    pub uuid: String,
    #[serde(default)]
    pub xuid: Option<String>,
    refresh: String,
}

impl std::fmt::Debug for Stored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stored")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn key_from(secret: &[u8]) -> ring::aead::LessSafeKey {
    use sha2::Digest as _;
    let mut hash = sha2::Sha256::new();
    hash.update(b"horizon vita account v1\0");
    hash.update(secret);
    let key = ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, &hash.finalize())
        .expect("a 32-byte key");
    ring::aead::LessSafeKey::new(key)
}

/// `stored` sealed with `secret` (the console's ID): the magic, a nonce, then the ciphertext.
pub fn seal(stored: &Stored, secret: &[u8]) -> Vec<u8> {
    let mut body = serde_json::to_vec(stored).unwrap_or_default();
    // A fresh nonce each save: the time in nanoseconds, never repeated on one console.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&nanos.to_le_bytes()[..12]);
    key_from(secret)
        .seal_in_place_append_tag(
            ring::aead::Nonce::assume_unique_for_key(nonce),
            ring::aead::Aad::empty(),
            &mut body,
        )
        .expect("sealing fits");
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&body);
    out
}

/// The account [`seal`] wrote with the same `secret`; none for anything else.
pub fn open(bytes: &[u8], secret: &[u8]) -> Option<Stored> {
    let rest = bytes.strip_prefix(MAGIC)?;
    let (nonce, sealed) = rest.split_at_checked(12)?;
    let mut sealed = sealed.to_vec();
    let nonce = ring::aead::Nonce::try_assume_unique_for_key(nonce).ok()?;
    let plain = key_from(secret)
        .open_in_place(nonce, ring::aead::Aad::empty(), &mut sealed)
        .ok()?;
    serde_json::from_slice(plain).ok()
}

/// The account kept in `dir`, if this console sealed it.
pub fn load(dir: &Path, secret: &[u8]) -> Option<Stored> {
    open(&std::fs::read(dir.join(ACCOUNT_FILE)).ok()?, secret)
}

fn save(dir: &Path, secret: &[u8], stored: &Stored) {
    let path = dir.join(ACCOUNT_FILE);
    let temporary = dir.join("account.dat.new");
    let written = std::fs::write(&temporary, seal(stored, secret))
        .and_then(|()| std::fs::rename(&temporary, &path));
    if let Err(e) = written {
        log::warn!("Horizon: the account could not be saved: {e}");
    }
}

// ----- Requests ----------------------------------------------------------------------------------

enum Body<'a> {
    Form(Vec<(&'a str, &'a str)>),
    Json(Value),
}

/// One request: its status and JSON body. Errors name the service, never the request.
fn send(
    method: &str,
    url: &str,
    bearer: Option<&str>,
    body: Option<Body>,
    service: &str,
) -> Result<(u16, Value), String> {
    let mut request = crate::auth::agent().request(method, url);
    if let Some(token) = bearer {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let result = match body {
        None => request.call(),
        Some(Body::Form(fields)) => request.send_form(&fields),
        Some(Body::Json(value)) => request
            .set("Accept", "application/json")
            .set("Content-Type", "application/json")
            .send_string(&value.to_string()),
    };
    let response = match result {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(transport)) => {
            // What failed (the name lookup, the connection, TLS) and why, for the screen and
            // the logs: the kind, its message and the causes, never the request.
            let mut cause = transport.message().map(str::to_owned).unwrap_or_default();
            let mut source = std::error::Error::source(&transport);
            while let Some(error) = source {
                cause = if cause.is_empty() {
                    error.to_string()
                } else {
                    format!("{cause}: {error}")
                };
                source = error.source();
            }
            let detail = format!("{} {cause}", transport.kind());
            log::warn!("Horizon: {service} unreachable: {detail}");
            horizon_threads::startup_trace(&format!("{service} unreachable: {detail}"));
            return Err(format!(
                "{} ({detail})",
                crate::lang::tr("Could not reach %s.", &[&service])
            ));
        }
    };
    let status = response.status();
    let text = response.into_string().unwrap_or_default();
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

fn field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn oauth_error(v: &Value) -> String {
    let key = match v.get("error").and_then(Value::as_str) {
        Some("authorization_declined") => "Sign-in was declined in the browser.",
        Some("expired_token") => "The sign-in code expired. Start again.",
        Some("invalid_grant") => "Your Microsoft sign-in expired. Sign in again.",
        Some("invalid_client" | "unauthorized_client") => {
            "Microsoft refused this build's app registration (client ID)."
        }
        _ => "Microsoft sign-in failed.",
    };
    crate::lang::get(key)
}

struct MsTokens {
    access: String,
    refresh: String,
}

fn ms_tokens(status: u16, v: &Value) -> Result<MsTokens, String> {
    match (status, field(v, "access_token"), field(v, "refresh_token")) {
        (200, Some(access), Some(refresh)) => Ok(MsTokens { access, refresh }),
        _ => Err(oauth_error(v)),
    }
}

/// The device code, then polls until the player approves it, the code expires or `cancelled`.
fn device_sign_in(client_id: &str, cancelled: &dyn Fn() -> bool) -> Result<MsTokens, String> {
    set_status(Status::Starting);
    let (status, v) = send(
        "POST",
        &format!("{MICROSOFT}/devicecode"),
        None,
        Some(Body::Form(vec![("client_id", client_id), ("scope", SCOPE)])),
        "Microsoft",
    )?;
    let (200, Some(code), Some(device_code)) =
        (status, field(&v, "user_code"), field(&v, "device_code"))
    else {
        return Err(oauth_error(&v));
    };
    let uri =
        field(&v, "verification_uri").unwrap_or_else(|| "https://www.microsoft.com/link".into());
    let mut interval = v
        .get("interval")
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(1, 60);
    let expires = now()
        + v.get("expires_in")
            .and_then(Value::as_u64)
            .unwrap_or(900)
            .min(3600);
    set_status(Status::Code { code, uri });
    loop {
        let until = Instant::now() + Duration::from_secs(interval);
        while Instant::now() < until {
            if cancelled() {
                return Err(crate::lang::get("Sign-in cancelled."));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if now() > expires {
            return Err(crate::lang::get("The sign-in code expired. Start again."));
        }
        let (status, v) = send(
            "POST",
            &format!("{MICROSOFT}/token"),
            None,
            Some(Body::Form(vec![
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", client_id),
                ("device_code", &device_code),
            ])),
            "Microsoft",
        )?;
        match v.get("error").and_then(Value::as_str) {
            Some("authorization_pending") => {}
            Some("slow_down") => interval = (interval + 5).min(60),
            _ => return ms_tokens(status, &v),
        }
    }
}

fn refresh_ms(client_id: &str, refresh: &str) -> Result<MsTokens, String> {
    let (status, v) = send(
        "POST",
        &format!("{MICROSOFT}/token"),
        None,
        Some(Body::Form(vec![
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh),
            ("scope", SCOPE),
        ])),
        "Microsoft",
    )?;
    ms_tokens(status, &v)
}

fn xsts_error(code: u64) -> String {
    let key = match code {
        2148916233 => {
            "This Microsoft account has no Xbox profile yet. Sign in once at xbox.com, then try again."
        }
        2148916235 => "Xbox Live is not available in your country or region.",
        2148916236 | 2148916237 => "This account needs adult verification on xbox.com first.",
        2148916238 => {
            "This is a child account: an adult has to add it to a Microsoft family first."
        }
        _ => "Xbox Live refused the sign-in.",
    };
    crate::lang::get(key)
}

/// The Minecraft access token and the Xbox user ID, from the Microsoft access token.
fn minecraft_login(ms_access: &str) -> Result<(String, Option<String>), String> {
    set_status_if_signing(Status::Working("Signing in to Xbox Live…"));
    let (status, xbl) = send(
        "POST",
        XBOX_USER,
        None,
        Some(Body::Json(json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={ms_access}"),
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
        }))),
        "Xbox Live",
    )?;
    let refused = || crate::lang::get("Xbox Live refused the sign-in.");
    let xbl_token = field(&xbl, "Token")
        .filter(|_| status == 200)
        .ok_or_else(refused)?;
    let (status, xsts) = send(
        "POST",
        XSTS,
        None,
        Some(Body::Json(json!({
            "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbl_token] },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT",
        }))),
        "Xbox Live",
    )?;
    if let Some(code) = xsts.get("XErr").and_then(Value::as_u64) {
        return Err(xsts_error(code));
    }
    let claims = xsts.pointer("/DisplayClaims/xui/0");
    let (Some(xsts_token), Some(uhs)) = (
        field(&xsts, "Token").filter(|_| status == 200),
        claims.and_then(|c| field(c, "uhs")),
    ) else {
        return Err(refused());
    };
    let xuid = claims.and_then(|c| field(c, "xid"));
    set_status_if_signing(Status::Working("Signing in to Minecraft…"));
    let xtoken = format!("XBL3.0 x={uhs};{xsts_token}");
    // `launcher/login` first, `login_with_xbox` as the fallback (the launcher's order).
    if let Ok((200, v)) = send(
        "POST",
        &format!("{MINECRAFT}/launcher/login"),
        None,
        Some(Body::Json(
            json!({ "xtoken": xtoken, "platform": "PC_LAUNCHER" }),
        )),
        "the Minecraft services",
    ) && let Some(token) = field(&v, "access_token")
    {
        return Ok((token, xuid));
    }
    let (status, mc) = send(
        "POST",
        &format!("{MINECRAFT}/authentication/login_with_xbox"),
        None,
        Some(Body::Json(json!({ "identityToken": xtoken }))),
        "the Minecraft services",
    )?;
    match (status, field(&mc, "access_token")) {
        (200, Some(token)) => Ok((token, xuid)),
        (403, _) => Err(crate::lang::get(
            "The Minecraft services refused this build: its app is not approved by Mojang yet.",
        )),
        (429, _) => Err(crate::lang::get(
            "Too many sign-ins in a short time. Wait a minute and try again.",
        )),
        _ => Err(crate::lang::get(
            "The Minecraft services refused the sign-in.",
        )),
    }
}

/// Whether the account owns Minecraft: Java Edition (Game Pass included).
fn owns_game(token: &str) -> Result<bool, String> {
    let (status, v) = send(
        "GET",
        &format!("{MINECRAFT}/entitlements/mcstore"),
        Some(token),
        None,
        "the Minecraft services",
    )?;
    if status != 200 {
        return Err(crate::lang::get(
            "Could not check which games this account owns.",
        ));
    }
    Ok(v.get("items")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|i| {
                matches!(
                    i.get("name").and_then(Value::as_str),
                    Some("game_minecraft" | "product_minecraft")
                )
            })
        }))
}

/// The profile's name and UUID (without dashes).
fn profile(token: &str) -> Result<(String, String), String> {
    let (status, v) = send(
        "GET",
        &format!("{MINECRAFT}/minecraft/profile"),
        Some(token),
        None,
        "the Minecraft services",
    )?;
    match (status, field(&v, "name"), field(&v, "id")) {
        (200, Some(name), Some(uuid)) => Ok((name, uuid.replace('-', "").to_lowercase())),
        (404, ..) => Err(crate::lang::get(
            "This account has no Minecraft profile yet. Create one at minecraft.net, then sign in again.",
        )),
        _ => Err(crate::lang::get("Could not read the Minecraft profile.")),
    }
}

fn session(stored: &Stored, token: String) -> Option<AuthSession> {
    let uuid = crate::auth::parse_uuid(&stored.uuid)?;
    let mut session = AuthSession::new(&stored.name, uuid, &token);
    session.xuid = stored.xuid.clone();
    Some(session)
}

fn set_status_if_signing(status: Status) {
    if signing_in() {
        set_status(status);
    }
}

// ----- What the game calls -----------------------------------------------------------------------

/// The session from the account kept in `dir`, renewed with the services: none without one, or
/// when they can't be reached (the game then plays offline under the kept name). The refresh
/// token the renewal gives replaces the kept one.
pub fn restore(dir: &Path, secret: &[u8]) -> Result<Option<AuthSession>, String> {
    let Some(client_id) = client_id() else {
        return Ok(None);
    };
    let Some(mut stored) = load(dir, secret) else {
        return Ok(None);
    };
    let ms = refresh_ms(client_id, &stored.refresh)?;
    stored.refresh = ms.refresh.clone();
    save(dir, secret, &stored);
    let (token, xuid) = minecraft_login(&ms.access)?;
    stored.xuid = xuid.or(stored.xuid);
    Ok(session(&stored, token))
}

/// Forgets the account kept in `dir`: the next starts play offline. The session this run holds
/// stays until it ends.
pub fn sign_out(dir: &Path) {
    match std::fs::remove_file(dir.join(ACCOUNT_FILE)) {
        Ok(()) => {
            log::info!("Horizon: signed out of Microsoft");
            set_status(Status::SignedOut);
        }
        Err(e) => set_status(Status::Failed(crate::lang::tr(
            "The account could not be removed: %s",
            &[&e],
        ))),
    }
}

/// Signs in on a thread of its own: the code for the player, then the services; the account is
/// kept in `dir` and `done` gets its session. A sign-in under way is left to finish.
pub fn start_sign_in(
    dir: std::path::PathBuf,
    secret: Vec<u8>,
    done: impl FnOnce(AuthSession) + Send + 'static,
) {
    if signing_in() {
        return;
    }
    let Some(client_id) = client_id() else {
        set_status(Status::Failed(crate::lang::get(
            "This build has no Microsoft sign-in (HORIZON_MSA_CLIENT_ID).",
        )));
        return;
    };
    set_status(Status::Starting);
    let spawned = std::thread::Builder::new()
        .name("Microsoft sign-in".into())
        .stack_size(1 << 20)
        .spawn(move || {
            let result = (|| {
                let ms = device_sign_in(client_id, &|| false)?;
                let (token, xuid) = minecraft_login(&ms.access)?;
                set_status(Status::Working("Checking the game is owned…"));
                if !owns_game(&token)? {
                    return Err(crate::lang::get(
                        "This account doesn't own Minecraft: Java Edition.",
                    ));
                }
                let (name, uuid) = profile(&token)?;
                let stored = Stored {
                    name,
                    uuid,
                    xuid,
                    refresh: ms.refresh,
                };
                save(&dir, &secret, &stored);
                Ok((stored, token))
            })();
            match result {
                Ok((stored, token)) => {
                    log::info!("Horizon: signed in to Microsoft as {}", stored.name);
                    set_status(Status::Done(stored.name.clone()));
                    if let Some(session) = session(&stored, token) {
                        done(session);
                    }
                }
                Err(e) => {
                    log::warn!("Horizon: Microsoft sign-in failed: {e}");
                    set_status(Status::Failed(e));
                }
            }
        });
    if spawned.is_err() {
        set_status(Status::Failed(crate::lang::get(
            "Microsoft sign-in failed.",
        )));
    }
}

/// How long the outcome stays on screen.
const SHOWN_AFTER: Duration = Duration::from_secs(8);

/// The sign-in panel over whatever the screen shows, while a sign-in is under way and for a few
/// seconds after: the code to enter and where, then the outcome.
pub fn draw(batch: &mut crate::hud::HudBatch, atlas: &crate::hud::HudAtlas) {
    use crate::text::Text;
    let (status, since) = status();
    let lines: Vec<(String, u32)> = match &status {
        Status::Idle => return,
        Status::Done(_) | Status::SignedOut | Status::Failed(_) if since > SHOWN_AFTER => return,
        Status::Starting => vec![(
            crate::lang::get("Asking Microsoft for a sign-in code…"),
            WHITE,
        )],
        Status::Code { code, uri } => vec![
            (
                crate::lang::get("On a phone or computer, open this page:"),
                WHITE,
            ),
            (uri.trim_start_matches("https://").to_owned(), YELLOW),
            (crate::lang::get("and enter this code:"), WHITE),
            (code.clone(), YELLOW),
        ],
        Status::Working(key) => vec![(crate::lang::get(key), WHITE)],
        Status::Done(name) => vec![(crate::lang::tr("Signed in as %s.", &[name]), GREEN)],
        Status::SignedOut => vec![
            (crate::lang::get("Signed out."), GREEN),
            (
                crate::lang::get("Horizon plays offline from its next start."),
                WHITE,
            ),
        ],
        Status::Failed(message) => vec![(message.clone(), RED)],
    };
    let title = crate::lang::get("Microsoft account");
    let line_height = 12.0;
    let width = std::iter::once(&title)
        .chain(lines.iter().map(|(text, _)| text))
        .map(|text| atlas.font.width_text(&Text::literal(text)))
        .fold(0.0f32, f32::max)
        .min(batch.width - 16.0)
        + 16.0;
    let height = (lines.len() as f32 + 1.0) * line_height + 18.0;
    let (x, y) = (
        ((batch.width - width) / 2.0).trunc(),
        ((batch.height - height) / 2.0).trunc(),
    );
    batch.fill(atlas, x, y, width, height, 0xF4_181410);
    batch.fill(atlas, x, y, width, 1.0, 0xFF_E05F7F);
    let mut line_y = y + 7.0;
    for (text, colour) in std::iter::once((title, 0xFF_FFB8C8)).chain(lines) {
        let text = Text::literal(&text);
        let tw = atlas.font.width_text(&text);
        batch.text_styled(
            atlas,
            &text,
            ((batch.width - tw) / 2.0).trunc(),
            line_y,
            colour,
            true,
        );
        line_y += line_height + if line_y == y + 7.0 { 4.0 } else { 0.0 };
    }
}

// The HUD batch takes colours as 0xAABBGGRR.
const WHITE: u32 = 0xFF_FFFFFF;
const YELLOW: u32 = 0xFF_55FFFF;
const GREEN: u32 = 0xFF_55FF55;
const RED: u32 = 0xFF_5555FF;

#[cfg(test)]
mod tests {
    use super::*;

    /// The account opens with the console's key it was sealed with, and with no other; its
    /// refresh token isn't in the file as text.
    #[test]
    fn a_kept_account_opens_only_on_its_console() {
        let stored = Stored {
            name: "Alex".into(),
            uuid: "0123456789abcdef0123456789abcdef".into(),
            xuid: None,
            refresh: "M.R3_BAY.secret-refresh-token".into(),
        };
        let sealed = seal(&stored, b"console one");
        assert!(!sealed.windows(6).any(|w| w == b"secret"));
        let back = open(&sealed, b"console one").expect("opens");
        assert_eq!(
            (back.name.as_str(), back.refresh.as_str()),
            ("Alex", "M.R3_BAY.secret-refresh-token")
        );
        assert!(open(&sealed, b"console two").is_none());
        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(open(&tampered, b"console one").is_none());
    }
}
