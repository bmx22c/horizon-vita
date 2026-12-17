//! The PS Vita's Microsoft account (`msa`), which no launcher hands over, and its LiveArea
//! button. The button (frame3 of `vita/livearea/.../template.xml`, `psla:-account`) starts or
//! resumes Horizon with the LiveArea parameter `-account`, an application event ([`poll`]): signed out, it signs in
//! (the code shown over the screens); signed in, it signs out. Its label follows: "Sign In" or
//! "Sign Out" once the game has run ([`label`], `sceLiveAreaUpdateFrameSync`), "Account" as
//! installed and wherever the update is refused.
#![cfg(target_os = "vita")]

fn dir() -> std::path::PathBuf {
    // The game folder is the working directory.
    std::path::PathBuf::new()
}

/// At start: `--sign-in` signs in at once (Vita3K, which passes no LiveArea parameter);
/// otherwise the kept account names the player and its session is renewed on a thread (offline,
/// the game plays under the kept name). The session counts for the worlds and servers opened
/// once it is in.
pub(super) fn start(player_name: &mut Option<String>, sign_in: bool) {
    let Some(secret) = horizon_threads::vita_console_id() else {
        return;
    };
    if sign_in {
        press();
        return;
    }
    let Some(stored) = horizon_client::msa::load(&dir(), &secret) else {
        label(false);
        return;
    };
    label(true);
    *player_name = Some(stored.name.clone());
    let _ = std::thread::Builder::new()
        .name("Microsoft session".into())
        .stack_size(1 << 20)
        .spawn(
            move || match horizon_client::msa::restore(&dir(), &secret) {
                Ok(Some(session)) => {
                    log::info!("Horizon: signed in as {}", session.name);
                    horizon_client::auth::set_current(session);
                    horizon_client::auth::prepare_chat_keys(true);
                }
                Ok(None) => {}
                Err(e) => log::warn!("Horizon: playing offline as {}: {e}", stored.name),
            },
        );
}

/// Takes the LiveArea button's press, at start or while the game runs: called each frame,
/// it asks the system every 15th.
pub(super) fn poll() {
    static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 15 != 0 {
        return;
    }
    // Vita3K answers every call with an empty event: only a link's parameter counts.
    if let Some(param) = horizon_threads::vita_take_livearea_param().filter(|p| !p.is_empty()) {
        log::info!("Horizon: LiveArea link pressed ({param})");
        if param.contains("account") {
            press();
        }
    }
}

/// The button: signs out when an account is kept, signs in otherwise.
fn press() {
    if horizon_client::msa::signing_in() {
        return;
    }
    let Some(secret) = horizon_threads::vita_console_id() else {
        return;
    };
    if horizon_client::msa::load(&dir(), &secret).is_some() {
        horizon_client::msa::sign_out(&dir());
        label(false);
        return;
    }
    horizon_client::msa::start_sign_in(dir(), secret, |session| {
        horizon_client::auth::set_current(session);
        horizon_client::auth::prepare_chat_keys(true);
        label(true);
    });
}

fn label(signed_in: bool) {
    horizon_client_render::vita_account_page::livearea_label(signed_in);
}
