#[cfg(not(target_arch = "wasm32"))]
fn main() {
    let listen =
        std::env::var("RUSTUDIO_CHAT_RELAY_ADDR").unwrap_or_else(|_| "127.0.0.1:8765".into());
    let token = match std::env::var("RUSTUDIO_CHAT_RELAY_TOKEN") {
        Ok(token) if !token.trim().is_empty() => token,
        _ => {
            eprintln!(
                "Set RUSTUDIO_CHAT_RELAY_TOKEN to a shared secret before starting the relay."
            );
            std::process::exit(2);
        }
    };

    if let Err(error) = rustudio::team_chat::run_relay(&listen, &token) {
        eprintln!("Team Chat relay failed: {error}");
        std::process::exit(1);
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {}
