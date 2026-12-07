//! The API keys, one for each provider, kept in the macOS Keychain.
//!
//! A key is typed into the app by the user and goes straight to the
//! Keychain; it is never written to a file or a log.

use std::sync::Mutex;

use crate::ai::Provider;

/// What the items are called in Keychain Access; each provider's key is
/// an account of its own under it.
const SERVICE: &str = "geckon";

/// Each provider's key as last read or stored, so the Keychain is asked
/// once per run. `None` until the first lookup; `Some(None)` if there is
/// no key.
static CACHED: Mutex<[Option<Option<String>>; Provider::ALL.len()]> = Mutex::new([None, None, None]);

/// What is remembered of `provider`'s key, handed to `with`.
fn cached<T>(provider: Provider, with: impl FnOnce(&mut Option<Option<String>>) -> T) -> T {
    let mut cached = CACHED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    with(&mut cached[provider as usize])
}

/// The stored key of `provider`, if there is one.
pub fn api_key(provider: Provider) -> Option<String> {
    cached(provider, |cached| cached.get_or_insert_with(|| platform::read(provider.keychain_account())).clone())
}

pub fn store_api_key(provider: Provider, key: &str) -> Result<(), String> {
    platform::store(provider.keychain_account(), key)?;
    cached(provider, |cached| *cached = Some(Some(key.to_string())));
    Ok(())
}

pub fn remove_api_key(provider: Provider) -> Result<(), String> {
    platform::remove(provider.keychain_account())?;
    cached(provider, |cached| *cached = Some(None));
    Ok(())
}

#[cfg(target_os = "macos")]
mod platform {
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };

    use super::SERVICE;

    /// "Item not found", which for a removal means there is nothing to do.
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

    pub fn read(account: &str) -> Option<String> {
        let key = get_generic_password(SERVICE, account).ok()?;
        String::from_utf8(key).ok().filter(|key| !key.is_empty())
    }

    pub fn store(account: &str, key: &str) -> Result<(), String> {
        set_generic_password(SERVICE, account, key.as_bytes()).map_err(|cause| cause.to_string())
    }

    pub fn remove(account: &str) -> Result<(), String> {
        match delete_generic_password(SERVICE, account) {
            Err(cause) if cause.code() != ERR_SEC_ITEM_NOT_FOUND => Err(cause.to_string()),
            _ => Ok(()),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    const UNSUPPORTED: &str = "Storing the key is only supported on macOS. Set the \
        provider's environment variable instead, such as ANTHROPIC_API_KEY.";

    pub fn read(_: &str) -> Option<String> {
        None
    }

    pub fn store(_: &str, _: &str) -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }

    pub fn remove(_: &str) -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }
}
