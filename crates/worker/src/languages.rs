use crate::model::language_asset_path;
use engine::Engine;
use lang::{LanguageCatalog, LanguageFile};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use worker::{Env, console_warn};

thread_local! {
    static LANGUAGE_CACHE: RefCell<HashMap<String, Arc<LanguageFile>>> =
        RefCell::new(HashMap::new());
}

/// Build an engine using the group's selected language. Language XML files are
/// shipped as Cloudflare static assets (`ASSETS` binding) and fetched on
/// demand; English stays embedded as the master fallback. Any fetch/parse
/// failure falls back to English, matching the C# `LoadLanguage` catch block.
pub async fn engine_for(env: &Env, language: &str) -> Engine {
    let language = if language.is_empty() {
        "English"
    } else {
        language
    };
    match load_locale(env, language).await {
        Ok(locale) => Engine::new(locale),
        Err(error) => {
            console_warn!("language '{language}' unavailable, using English: {error}");
            Engine::embedded_english()
        }
    }
}

async fn load_locale(env: &Env, language: &str) -> Result<lang::Locale, String> {
    let english = load_language_file(env, "English").await?;

    let mut catalog =
        LanguageCatalog::from_english(english).map_err(|error| error.to_string())?;

    if language != "English" {
        let file = load_language_file(env, language).await?;
        catalog.insert_file(file);
    }

    if let Some(fallback) = lang::builtin_fallback_for(language)
        && fallback.file_name != language
        && fallback.file_name != "English"
    {
        match load_language_file(env, fallback.file_name).await {
            Ok(file) => catalog.insert_file(file),
            Err(error) => {
                console_warn!(
                    "fallback language '{}' unavailable: {error}",
                    fallback.file_name
                );
            }
        }
    }

    let mut rng = |_| 0;
    catalog
        .load_locale(language, false, &mut rng)
        .map_err(|error| error.to_string())
}


async fn load_language_file(env: &Env, file_name: &str) -> Result<Arc<LanguageFile>, String> {
    if let Some(cached) = LANGUAGE_CACHE.with(|cache| cache.borrow().get(file_name).cloned()) {
        return Ok(cached);
    }

    let file = if file_name == "English" {
        Arc::new(LanguageFile::embedded_english().map_err(|error| error.to_string())?)
    } else {
        let xml = fetch_language_xml(env, file_name).await?;
        Arc::new(
            LanguageFile::from_xml(&xml, file_name)
                .map_err(|error| format!("parse {file_name}.xml: {error}"))?,
        )
    };

    LANGUAGE_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .insert(file_name.to_owned(), file.clone());
    });
    Ok(file)
}

async fn fetch_language_xml(env: &Env, file_name: &str) -> Result<String, String> {
    let assets = env
        .assets("ASSETS")
        .map_err(|error| format!("ASSETS binding unavailable: {error}"))?;
    let path = language_asset_path(file_name);
    let url = format!("https://assets.local{path}");
    let mut response = assets
        .fetch(url, None)
        .await
        .map_err(|error| format!("fetch {file_name}.xml: {error}"))?;
    if response.status_code() != 200 {
        return Err(format!(
            "fetch {file_name}.xml: HTTP {}",
            response.status_code()
        ));
    }
    response
        .text()
        .await
        .map_err(|error| format!("read {file_name}.xml: {error}"))
}
