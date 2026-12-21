//! Where the helper keeps the player's saves: memory cards and save slots, in its own folder under the user's data
//! directory. The window names them by the disc's identity and a slot number, never by path, so a window that
//! misbehaves can't make this process write anywhere else.

use std::path::PathBuf;

/// The folder's name under the platform's data directory.
const APP_DIR: &str = "Amity Rewind";
/// A disc's identity: SHA-256 hex (media.rs `disc_identity`).
const DISC_ID_LEN: usize = 64;
/// Save slots per disc the player picks from.
pub const SLOTS: u8 = 8;
/// One more slot, past the player's: the window saves there when the player leaves, to continue from later.
pub const AUTO_SLOT: u8 = SLOTS;

/// Replaces the whole folder (tools/netplay-sim.mjs points it at a temporary one).
const DATA_DIR_ENV: &str = "REWIND_DATA_DIR";

/// The user's data directory: Application Support on macOS, %APPDATA% on Windows, $XDG_DATA_HOME or ~/.local/share.
fn data_dir() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(target_os = "macos") {
        return env("HOME").map(|h| h.join("Library/Application Support"));
    }
    if cfg!(windows) {
        return env("APPDATA");
    }
    env("XDG_DATA_HOME").or_else(|| env("HOME").map(|h| h.join(".local/share")))
}

/// Whether `id` is a disc identity: exactly what a file name may hold, nothing a path could misread.
pub fn is_disc_id(id: &str) -> bool {
    id.len() == DISC_ID_LEN && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn file(kind: &str, name: String) -> Result<PathBuf, String> {
    let root = match std::env::var_os(DATA_DIR_ENV).filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => data_dir().ok_or("no data directory for this user")?.join(APP_DIR),
    };
    let dir = root.join(kind);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    Ok(dir.join(name))
}

/// The memory card the player uses with this disc.
pub fn card(disc_id: &str) -> Result<PathBuf, String> {
    if !is_disc_id(disc_id) {
        return Err("not a disc identity".into());
    }
    file("cards", format!("{disc_id}.mcd"))
}

/// A save slot of this disc, the player's or the automatic one.
pub fn slot(disc_id: &str, slot: u8) -> Result<PathBuf, String> {
    if !is_disc_id(disc_id) || slot > AUTO_SLOT {
        return Err("not a disc identity and slot".into());
    }
    file("states", format!("{disc_id}-{slot}.state"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_identities() {
        assert!(is_disc_id(&"a".repeat(64)));
        assert!(!is_disc_id(&"A".repeat(64)));
        assert!(!is_disc_id("../../etc/passwd"));
        assert!(!is_disc_id(&format!("{}/x", "a".repeat(62))));
        assert!(slot(&"a".repeat(64), AUTO_SLOT + 1).is_err());
    }
}
