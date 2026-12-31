use crate::LangError;
use crate::builtin::{fallback_candidate_cmp, is_primary_variant};
use crate::format::{format_composite, format_html};
use crate::lang_file::LanguageFile;
use crate::special::special_string;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

/// Injected random index source, matching `Program.R.Next(count)`.
pub trait RandomIndex {
    /// Return an index in `0..upper`. `upper` is always greater than zero.
    fn next_index(&mut self, upper: usize) -> usize;
}

impl<F> RandomIndex for F
where
    F: FnMut(usize) -> usize,
{
    fn next_index(&mut self, upper: usize) -> usize {
        self(upper)
    }
}

#[derive(Clone, Debug)]
pub struct LanguageCatalog {
    languages: BTreeMap<String, Arc<LanguageFile>>,
    english: Arc<LanguageFile>,
}

impl LanguageCatalog {
    /// Load every `*.xml` file in a language directory.
    ///
    /// `English.xml` is required because it is the master fallback file.
    pub fn load_dir(directory: impl AsRef<Path>) -> Result<Self, LangError> {
        let directory = directory.as_ref();
        let entries = fs::read_dir(directory).map_err(|source| LangError::Io {
            path: directory.to_path_buf(),
            source,
        })?;

        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| LangError::Io {
                path: directory.to_path_buf(),
                source,
            })?;
            let path = entry.path();
            let is_file = entry
                .file_type()
                .map_err(|source| LangError::Io {
                    path: path.clone(),
                    source,
                })?
                .is_file();
            let is_xml = path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("xml"));
            if is_file && is_xml {
                paths.push(path);
            }
        }
        paths.sort();

        let mut languages = BTreeMap::new();
        for path in paths {
            let file = LanguageFile::from_path(&path)?;
            let key = file.file_name.clone();
            languages.insert(key, Arc::new(file));
        }

        let english = languages
            .get("English")
            .cloned()
            .ok_or(LangError::MissingEnglish)?;

        Ok(Self { languages, english })
    }

    /// Catalog containing only the embedded master English language.
    ///
    /// The serverless Worker starts from this catalog and inserts additional
    /// languages as they are loaded from static assets.
    pub fn english_only() -> Result<Self, LangError> {
        Self::from_english(Arc::new(LanguageFile::embedded_english()?))
    }

    pub fn from_english(english: Arc<LanguageFile>) -> Result<Self, LangError> {
        if english.file_name != "English" {
            return Err(LangError::MissingEnglish);
        }

        let mut languages = BTreeMap::new();
        languages.insert(english.file_name.clone(), english.clone());

        Ok(Self { languages, english })
    }

    /// Add an already parsed language file.
    pub fn insert_file(&mut self, file: Arc<LanguageFile>) {
        let key = file.file_name.clone();
        if key == "English" {
            self.english = file.clone();
        }
        self.languages.insert(key, file);
    }

    /// Add a language parsed from XML in memory.
    pub fn insert_xml(
        &mut self,
        file_name: impl Into<String>,
        xml: &str,
    ) -> Result<Arc<LanguageFile>, LangError> {
        let file = Arc::new(LanguageFile::from_xml(xml, file_name)?);
        self.insert_file(file.clone());
        Ok(file)
    }

    pub fn get(&self, file_name: &str) -> Option<Arc<LanguageFile>> {
        self.languages.get(file_name).cloned()
    }

    pub fn english(&self) -> &LanguageFile {
        &self.english
    }

    pub fn english_arc(&self) -> Arc<LanguageFile> {
        self.english.clone()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Arc<LanguageFile>)> {
        self.languages.iter()
    }

    pub fn len(&self) -> usize {
        self.languages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.languages.is_empty()
    }

    /// Replace or insert one language file, matching the periodic reload.
    pub fn reload_file(&mut self, path: impl AsRef<Path>) -> Result<Arc<LanguageFile>, LangError> {
        let file = Arc::new(LanguageFile::from_path(path)?);
        let key = file.file_name.clone();
        if key == "English" {
            self.english = file.clone();
        }
        self.languages.insert(key, file.clone());
        Ok(file)
    }

    /// Port of the random-variant branch of `Game.LoadLanguage`.
    pub fn choose_random_variant(
        &self,
        language: &str,
        rng: &mut dyn RandomIndex,
    ) -> Result<Arc<LanguageFile>, LangError> {
        let target = self
            .get(language)
            .ok_or_else(|| LangError::MissingLanguageFile {
                language: language.to_owned(),
            })?;

        let mut base_files: Vec<Arc<LanguageFile>> = self
            .languages
            .values()
            .filter(|candidate| candidate.base == target.base)
            .cloned()
            .collect();

        // If any non-NSFW variant exists for the base language, exclude NSFW.
        if base_files
            .iter()
            .any(|candidate| !is_nsfw(&candidate.file_name))
        {
            base_files.retain(|candidate| !is_nsfw(&candidate.file_name));
        }

        let index = choose_index(rng, base_files.len());
        Ok(base_files[index].clone())
    }

    /// Port of `Game.LoadLanguage` selection and fallback lookup.
    pub fn select_locale(
        &self,
        language: &str,
        random_variant: bool,
        rng: &mut dyn RandomIndex,
    ) -> Result<Locale, LangError> {
        let file = if random_variant {
            self.choose_random_variant(language, rng)?
        } else {
            self.get(language)
                .ok_or_else(|| LangError::MissingLanguageFile {
                    language: language.to_owned(),
                })?
        };

        let locale_language = if random_variant {
            file.file_name.clone()
        } else {
            language.to_owned()
        };

        // Mirrors: Base == Locale.Base && FileName != language && IsDefault.
        // When a family marks several files as default, choose the primary
        // normal variant and the most complete translation deterministically.
        let fallback = self
            .languages
            .values()
            .filter(|candidate| {
                candidate.base == file.base
                    && candidate.file_name != language
                    && candidate.is_default
            })
            .min_by(|left, right| {
                fallback_candidate_cmp(
                    is_primary_variant(
                        &left.file_name,
                        left.name.as_deref(),
                        left.variant.as_deref(),
                    ),
                    left.string_count(),
                    &left.file_name,
                    is_primary_variant(
                        &right.file_name,
                        right.name.as_deref(),
                        right.variant.as_deref(),
                    ),
                    right.string_count(),
                    &right.file_name,
                )
            })
            .cloned();

        Ok(Locale {
            language: locale_language,
            base: file.base.clone(),
            file,
            fallback,
            english: self.english.clone(),
        })
    }

    /// `select_locale`, falling back to non-random English on failure, like
    /// the catch block in `Game.LoadLanguage`.
    pub fn load_locale(
        &self,
        language: &str,
        random_variant: bool,
        rng: &mut dyn RandomIndex,
    ) -> Result<Locale, LangError> {
        match self.select_locale(language, random_variant, rng) {
            Ok(locale) => Ok(locale),
            Err(error) => {
                if language != "English" || random_variant {
                    self.select_locale("English", false, rng)
                } else {
                    Err(error)
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Locale {
    pub language: String,
    pub base: Option<String>,
    pub file: Arc<LanguageFile>,
    pub fallback: Option<Arc<LanguageFile>>,
    pub english: Arc<LanguageFile>,
}

impl Locale {
    /// Port of `Game.GetLocaleString`.
    ///
    /// Resolution order is special strings, localized file, optional fallback
    /// file, then master English. Localized values containing `/join`, blank
    /// values, or formatting failures retry from master English.
    pub fn get_locale_string(
        &self,
        key: &str,
        args: &[&str],
        rng: &mut dyn RandomIndex,
    ) -> Result<String, LangError> {
        match self.get_localized_string(key, args, rng) {
            Ok(value) => Ok(value),
            Err(_) => self.get_english_string(key, args, rng),
        }
    }

    fn get_localized_string(
        &self,
        key: &str,
        args: &[&str],
        rng: &mut dyn RandomIndex,
    ) -> Result<String, LangError> {
        if let Some(special) = special_string(key) {
            return format_selected(key, special, args);
        }

        let values = self
            .file
            .values(key)
            .or_else(|| self.fallback.as_ref().and_then(|file| file.values(key)))
            .or_else(|| self.english.values(key))
            .ok_or_else(|| LangError::MissingString {
                key: key.to_owned(),
            })?;

        if values.is_empty() {
            return Err(LangError::NoValues {
                key: key.to_owned(),
            });
        }
        let selected = &values[choose_index(rng, values.len())];

        if selected.to_lowercase().contains("/join") {
            return Err(LangError::DisallowedJoin {
                key: key.to_owned(),
            });
        }

        if selected.trim().is_empty() {
            let english_values =
                self.english
                    .values(key)
                    .ok_or_else(|| LangError::MissingString {
                        key: key.to_owned(),
                    })?;
            if english_values.is_empty() {
                return Err(LangError::NoValues {
                    key: key.to_owned(),
                });
            }
            let english_selected = &english_values[choose_index(rng, english_values.len())];
            return format_selected(key, english_selected, args);
        }

        format_selected(key, selected, args)
    }

    fn get_english_string(
        &self,
        key: &str,
        args: &[&str],
        rng: &mut dyn RandomIndex,
    ) -> Result<String, LangError> {
        let values = self
            .english
            .values(key)
            .ok_or_else(|| LangError::MissingString {
                key: key.to_owned(),
            })?;
        if values.is_empty() {
            return Err(LangError::NoValues {
                key: key.to_owned(),
            });
        }
        let selected = &values[choose_index(rng, values.len())];
        format_selected(key, selected, args)
    }
}

fn is_nsfw(file_name: &str) -> bool {
    file_name.to_lowercase().contains("nsfw")
}

fn choose_index(rng: &mut dyn RandomIndex, len: usize) -> usize {
    debug_assert!(len > 0);
    rng.next_index(len) % len
}

fn format_selected(key: &str, value: &str, args: &[&str]) -> Result<String, LangError> {
    let html = format_html(value);
    let formatted = format_composite(&html, args).map_err(|source| LangError::Format {
        key: key.to_owned(),
        source,
    })?;
    Ok(formatted.replace("\\n", platform_newline()))
}

fn platform_newline() -> &'static str {
    if cfg!(windows) { "\r\n" } else { "\n" }
}
