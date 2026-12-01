//! The Anthropic API key, kept in the macOS Keychain.
//!
//! The key is typed into the app by the user and goes straight to the
//! Keychain; it is never written to a file or a log.

use std::sync::Mutex;

/// What the item is called in Keychain Access.
const SERVICE: &str = "geckon";
const ACCOUNT: &str = "anthropic-api-key";

/// The key as last read or stored, so the Keychain is asked once per run.
/// `None` until the first lookup; `Some(None)` if there is no key.
static CACHED: Mutex<Option<Option<String>>> = Mutex::new(None);

/// The stored key, if there is one.
pub fn api_key() -> Option<String> {
    let mut cached = CACHED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    cached.get_or_insert_with(platform::read).clone()
}

pub fn store_api_key(key: &str) -> Result<(), String> {
    platform::store(key)?;
    let mut cached = CACHED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *cached = Some(Some(key.to_string()));
    Ok(())
}

pub fn remove_api_key() -> Result<(), String> {
    platform::remove()?;
    let mut cached = CACHED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *cached = Some(None);
    Ok(())
}

#[cfg(target_os = "macos")]
mod platform {
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };

    use super::{ACCOUNT, SERVICE};

    /// "Item not found", which for a removal means there is nothing to do.
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

    pub fn read() -> Option<String> {
        let key = get_generic_password(SERVICE, ACCOUNT).ok()?;
        String::from_utf8(key).ok().filter(|key| !key.is_empty())
    }

    pub fn store(key: &str) -> Result<(), String> {
        set_generic_password(SERVICE, ACCOUNT, key.as_bytes()).map_err(|cause| cause.to_string())
    }

    pub fn remove() -> Result<(), String> {
        match delete_generic_password(SERVICE, ACCOUNT) {
            Err(cause) if cause.code() != ERR_SEC_ITEM_NOT_FOUND => Err(cause.to_string()),
            _ => Ok(()),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    const UNSUPPORTED: &str = "Storing the key is only supported on macOS. Set the \
        ANTHROPIC_API_KEY environment variable instead.";

    pub fn read() -> Option<String> {
        None
    }

    pub fn store(_: &str) -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }

    pub fn remove() -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }
}
