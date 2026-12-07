//! Whose model the assistant talks to, and what follows from that: where
//! the requests go, how they are shaped, and which key opens the door.

use std::sync::RwLock;

/// A company whose models geckon can talk to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    Anthropic,
    OpenAi,
    DeepSeek,
}

/// How a request is shaped and its answer read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire {
    /// Anthropic's Messages, which is also how geckon keeps a conversation.
    Messages,
    /// OpenAI's Responses: the only way its current models call tools.
    Responses,
    /// Chat Completions, as DeepSeek speaks it.
    ChatCompletions,
}

/// The provider and the address the settings name, when they name one
/// rather than leave it to the model's name.
static CHOSEN: RwLock<(Option<Provider>, Option<String>)> = RwLock::new((None, None));

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Anthropic, Provider::OpenAi, Provider::DeepSeek];

    /// The provider as the settings file names it.
    pub fn key(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
            Provider::DeepSeek => "deepseek",
        }
    }

    /// The provider as it is named to the user.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Anthropic => "Anthropic",
            Provider::OpenAi => "OpenAI",
            Provider::DeepSeek => "DeepSeek",
        }
    }

    pub fn named(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|provider| provider.key() == key.trim().to_ascii_lowercase())
    }

    /// Whose a model is, by its name. A name that says nothing is taken
    /// for Anthropic's, as every name was before there were others.
    pub fn of_model(model: &str) -> Self {
        let model = model.trim().to_ascii_lowercase();
        // OpenAI's reasoning models are a letter and a number: o3, o4-mini.
        let o_series = model.strip_prefix('o').is_some_and(|rest| rest.starts_with(|next: char| next.is_ascii_digit()));
        match model.as_str() {
            _ if model.starts_with("deepseek") => Provider::DeepSeek,
            _ if model.starts_with("gpt") || model.starts_with("chatgpt") || model.starts_with("codex") || o_series => Provider::OpenAi,
            _ => Provider::Anthropic,
        }
    }

    /// The provider in force for `model`: the one the settings name, or
    /// else the one the model's name says.
    pub fn for_model(model: &str) -> Self {
        let chosen = CHOSEN.read().ok().and_then(|chosen| chosen.0);
        chosen.unwrap_or_else(|| Self::of_model(model))
    }

    pub fn wire(self) -> Wire {
        match self {
            Provider::Anthropic => Wire::Messages,
            Provider::OpenAi => Wire::Responses,
            Provider::DeepSeek => Wire::ChatCompletions,
        }
    }

    /// Where its requests go unless the settings or the environment say
    /// otherwise.
    pub fn usual_address(self) -> &'static str {
        match self {
            Provider::Anthropic => "https://api.anthropic.com",
            Provider::OpenAi => "https://api.openai.com",
            Provider::DeepSeek => "https://api.deepseek.com",
        }
    }

    /// The path of the one request geckon makes, after the address.
    pub fn path(self) -> &'static str {
        match self {
            Provider::Anthropic => "/v1/messages",
            Provider::OpenAi => "/v1/responses",
            Provider::DeepSeek => "/chat/completions",
        }
    }

    /// The variable of the environment that names another address.
    pub fn address_variable(self) -> &'static str {
        match self {
            Provider::Anthropic => "ANTHROPIC_BASE_URL",
            Provider::OpenAi => "OPENAI_BASE_URL",
            Provider::DeepSeek => "DEEPSEEK_BASE_URL",
        }
    }

    /// The variable of the environment that holds its key.
    pub fn key_variable(self) -> &'static str {
        match self {
            Provider::Anthropic => "ANTHROPIC_API_KEY",
            Provider::OpenAi => "OPENAI_API_KEY",
            Provider::DeepSeek => "DEEPSEEK_API_KEY",
        }
    }

    /// What its key is filed under in the Keychain.
    pub fn keychain_account(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic-api-key",
            Provider::OpenAi => "openai-api-key",
            Provider::DeepSeek => "deepseek-api-key",
        }
    }

    /// How its keys begin, to show in the field one is pasted into.
    pub fn key_hint(self) -> &'static str {
        match self {
            Provider::Anthropic => "sk-ant-…",
            Provider::OpenAi | Provider::DeepSeek => "sk-…",
        }
    }

    /// Its small, fast model, which suggests how a line goes on.
    pub fn small_model(self) -> &'static str {
        match self {
            Provider::Anthropic => "claude-haiku-5-5",
            Provider::OpenAi => "gpt-6-luna",
            Provider::DeepSeek => "deepseek-flash",
        }
    }

    /// Where the requests for `self` go: the address the settings name,
    /// or the environment's, or its usual one. Without a slash at the end.
    pub fn address(self) -> String {
        // The settings' address is that of the provider they name, and of no other.
        let chosen = CHOSEN.read().ok().and_then(|chosen| chosen.1.clone().filter(|_| chosen.0 == Some(self)));
        let named = chosen.or_else(|| std::env::var(self.address_variable()).ok().filter(|address| !address.is_empty()));
        named.unwrap_or_else(|| self.usual_address().to_string()).trim_end_matches('/').to_string()
    }
}

/// The models the settings screen offers in turn. Any other name can be
/// typed into the settings file.
pub const KNOWN_MODELS: [&str; 10] = [
    "claude-opus-5-5",
    "claude-fable-5-2",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "gpt-6.2-astra",
    "gpt-6.2-sol",
    "gpt-6.1-terra",
    "gpt-6-luna",
    "deepseek-v4-pro",
    "deepseek-flash",
];

/// What the settings say of the provider and the address, read: `provider`
/// empty or "auto" leaves it to the model's name, `address` empty to the
/// provider. An address has to come with the provider it is the address
/// of: without one, a change of model would send the key of one provider
/// to the address of another.
pub fn chosen(provider: &str, address: &str) -> Result<(Option<Provider>, Option<String>), String> {
    let provider = match provider.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => None,
        named => Some(Provider::named(named).ok_or_else(|| {
            let known: Vec<&str> = Provider::ALL.iter().map(|provider| provider.key()).collect();
            format!("\"ai_provider\" must be auto or one of {}", known.join(", "))
        })?),
    };
    let address = Some(address.trim().to_string()).filter(|address| !address.is_empty());
    match (&provider, &address) {
        (None, Some(_)) => Err("\"ai_base_url\" needs \"ai_provider\" to say whose address it is".to_string()),
        (_, Some(address)) if !address.starts_with("https://") && !address.starts_with("http://") => {
            Err("\"ai_base_url\" must begin with https:// or http://".to_string())
        }
        _ => Ok((provider, address)),
    }
}

/// Puts in force what the settings say of the provider and the address.
/// Says what is wrong with what it cannot take, and then changes nothing.
pub fn choose(provider: &str, address: &str) -> Result<(), String> {
    let read = chosen(provider, address)?;
    if let Ok(mut chosen) = CHOSEN.write() {
        *chosen = read;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_models_name_says_whose_it_is() {
        for (model, provider) in [
            ("claude-opus-5-5", Provider::Anthropic),
            ("claude-haiku-5-5", Provider::Anthropic),
            ("gpt-6.2-astra", Provider::OpenAi),
            ("GPT-5.6-terra", Provider::OpenAi),
            ("o4-mini", Provider::OpenAi),
            ("o3", Provider::OpenAi),
            ("codex-mini-latest", Provider::OpenAi),
            ("deepseek-v4-pro", Provider::DeepSeek),
            (" deepseek-flash ", Provider::DeepSeek),
            // A name that says nothing, and one that only begins like another's.
            ("my-own-model", Provider::Anthropic),
            ("opus", Provider::Anthropic),
            ("", Provider::Anthropic),
        ] {
            assert_eq!(Provider::of_model(model), provider, "{model}");
        }
        for model in KNOWN_MODELS {
            let whose = match model.split('-').next() {
                Some("claude") => Provider::Anthropic,
                Some("gpt") => Provider::OpenAi,
                _ => Provider::DeepSeek,
            };
            assert_eq!(Provider::of_model(model), whose, "{model}");
        }
    }

    #[test]
    fn each_provider_has_its_own_address_key_and_way_of_speaking() {
        let of = |provider: Provider| (provider.usual_address(), provider.path(), provider.wire());
        assert_eq!(of(Provider::Anthropic), ("https://api.anthropic.com", "/v1/messages", Wire::Messages));
        assert_eq!(of(Provider::OpenAi), ("https://api.openai.com", "/v1/responses", Wire::Responses));
        assert_eq!(of(Provider::DeepSeek), ("https://api.deepseek.com", "/chat/completions", Wire::ChatCompletions));
        let mut accounts: Vec<&str> = Provider::ALL.iter().map(|provider| provider.keychain_account()).collect();
        accounts.dedup();
        assert_eq!(accounts, ["anthropic-api-key", "openai-api-key", "deepseek-api-key"]);
        for provider in Provider::ALL {
            assert_eq!(Provider::named(provider.key()), Some(provider));
            assert_eq!(Provider::of_model(provider.small_model()), provider);
        }
        assert_eq!(Provider::named(" OpenAI "), Some(Provider::OpenAi));
        assert_eq!(Provider::named("mistral"), None);
    }

    #[test]
    fn the_settings_name_a_provider_and_an_address_only_together() {
        assert_eq!(chosen("", ""), Ok((None, None)));
        assert_eq!(chosen(" Auto ", ""), Ok((None, None)));
        assert_eq!(chosen("deepseek", ""), Ok((Some(Provider::DeepSeek), None)));
        assert_eq!(chosen("openai", " http://127.0.0.1:8080/ "), Ok((Some(Provider::OpenAi), Some("http://127.0.0.1:8080/".to_string()))));
        assert!(chosen("mistral", "").unwrap_err().contains("anthropic, openai, deepseek"));
        // An address alone would get whichever key the model's name called for.
        assert!(chosen("", "https://example.com").unwrap_err().contains("ai_provider"));
        assert!(chosen("deepseek", "example.com").unwrap_err().contains("https://"));
    }
}
