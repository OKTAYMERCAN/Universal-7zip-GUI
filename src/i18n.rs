//! Translations (eight languages, embedded in the executable).
//!
//! The dictionary lives in `assets/i18n.json` and is compiled in with `include_str!`, so there
//! are no files to ship. Its layout is:
//!
//! ```text
//! { "langs": [["en","English"], ["tr","Türkçe"], …],
//!   "d":     { "en": { "key": "text", … }, "tr": { … }, … } }
//! ```
//!
//! # Key conventions
//!
//! | prefix | meaning |
//! |--------|---------|
//! | `e.<CODE>` | error messages for [`crate::core::Err`] codes; `{0}` is replaced by the argument |
//! | `k.<Name>` | labels of 7-Zip archive properties (`k.Method`, `k.Solid` …) |
//! | anything else | ordinary UI texts |
//!
//! Placeholders are written `{0}`, `{1}` … and filled by [`I18n::tf`]. A missing translation
//! falls back to English, a missing English text to the key itself, so the UI never shows blanks.
//!
//! Adding a language or text: edit `tools/i18n_extra.js` (the source of the additions) and
//! regenerate `assets/i18n.json`, or add the key to the JSON directly.
use crate::core::Err;
use std::collections::HashMap;

/// The loaded dictionary plus the currently selected language.
pub struct I18n {
    /// Available languages as `(code, native name)` pairs, in menu order.
    pub langs: Vec<(String, String)>,
    /// `language code -> key -> text`.
    d: HashMap<String, HashMap<String, String>>,
    /// Code of the active language (always one that exists in the dictionary).
    pub lang: String,
}

impl I18n {
    /// Parses the embedded dictionary and activates `lang` (falls back to English if unknown).
    ///
    /// # Panics
    ///
    /// Only if the embedded `assets/i18n.json` is malformed, which is a build-time mistake.
    pub fn load(lang: &str) -> I18n {
        let v: serde_json::Value = serde_json::from_str(include_str!("../assets/i18n.json")).expect("i18n.json");
        let langs = v["langs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p[0].as_str().unwrap().to_string(), p[1].as_str().unwrap().to_string()))
            .collect();
        let mut d = HashMap::new();
        for (l, m) in v["d"].as_object().unwrap() {
            let mut mm = HashMap::new();
            for (k, s) in m.as_object().unwrap() {
                mm.insert(k.clone(), s.as_str().unwrap_or("").to_string());
            }
            d.insert(l.clone(), mm);
        }
        let mut i = I18n { langs, d, lang: "en".into() };
        i.set_lang(lang);
        i
    }
    /// Switches the active language; unknown codes select English.
    pub fn set_lang(&mut self, l: &str) {
        self.lang = if self.d.contains_key(l) { l.to_string() } else { "en".to_string() };
    }
    /// Translates `key`: active language, then English, then the key itself.
    pub fn t(&self, key: &str) -> String {
        self.d
            .get(&self.lang)
            .and_then(|m| m.get(key))
            .or_else(|| self.d.get("en").and_then(|m| m.get(key)))
            .cloned()
            .unwrap_or_else(|| key.to_string())
    }
    /// Like [`I18n::t`] but replaces `{0}`, `{1}` … with `args`.
    pub fn tf(&self, key: &str, args: &[&str]) -> String {
        let mut s = self.t(key);
        for (i, a) in args.iter().enumerate() {
            s = s.replace(&format!("{{{i}}}"), a);
        }
        s
    }
    /// Translates an [`crate::core::Err`] via its `e.<code>` key; unknown codes are shown as `CODE: arg`.
    pub fn err(&self, e: &Err) -> String {
        let k = format!("e.{}", e.code);
        let has = self.d.get("en").map(|m| m.contains_key(&k)).unwrap_or(false);
        if has {
            self.tf(&k, &[e.arg.as_deref().unwrap_or("")])
        } else {
            format!("{}{}", e.code, e.arg.as_ref().map(|a| format!(": {a}")).unwrap_or_default())
        }
    }
    /// Translates a 7-Zip archive property name through its `k.<name>` key; unknown names are returned as is.
    pub fn prop(&self, k: &str) -> String {
        let key = format!("k.{k}");
        let loc = self.d.get(&self.lang).and_then(|m| m.get(&key)).cloned();
        loc.or_else(|| self.d.get("en").and_then(|m| m.get(&key)).cloned()).unwrap_or_else(|| k.to_string())
    }
}

/// Best guess of the user's UI language, two letters, e.g. "tr".
pub fn system_lang() -> String {
    for k in ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"] {
        if let Ok(v) = std::env::var(k) {
            let l: String = v.chars().take(2).collect::<String>().to_lowercase();
            if l.len() == 2 && l != "c" && l.chars().all(|c| c.is_ascii_alphabetic()) {
                return l;
            }
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetUserDefaultLocaleName(buf: *mut u16, len: i32) -> i32;
        }
        let mut buf = [0u16; 85];
        let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), 85) };
        if n > 2 {
            return String::from_utf16_lossy(&buf[..2]).to_lowercase();
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(o) = std::process::Command::new("defaults").args(["read", "-g", "AppleLanguages"]).output() {
            let t = String::from_utf8_lossy(&o.stdout).to_string();
            if let Some(i) = t.find('"') {
                return t[i + 1..].chars().take(2).collect::<String>().to_lowercase();
            }
        }
    }
    "en".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every language has every English key with the same `{n}` placeholders, and every key the
    /// source code asks for exists.
    #[test]
    fn dictionary_is_complete() {
        let tr = I18n::load("en");
        let en = tr.d.get("en").unwrap();
        let ph = |s: &str| {
            let mut v: Vec<String> = regex::Regex::new(r"\{\d\}").unwrap().find_iter(s).map(|m| m.as_str().to_string()).collect();
            v.sort();
            v.dedup();
            v
        };
        for (lang, m) in &tr.d {
            for (k, v) in en {
                let t = m.get(k).unwrap_or_else(|| panic!("{lang}: missing key {k}"));
                if !k.starts_with("e.") && k != "noFontHint" {
                    assert!(!t.is_empty(), "{lang}: empty text for {k}");
                }
                assert_eq!(ph(v), ph(t), "{lang}: placeholders of {k} differ");
            }
        }
        assert!(tr.langs.iter().any(|(c, _)| c == "ja"));
        let re = regex::Regex::new(r#"\b(?:t|tf|prop)\("([A-Za-z][A-Za-z0-9_.]*)""#).unwrap();
        for (file, src) in [("app.rs", include_str!("app.rs")), ("dialogs.rs", include_str!("dialogs.rs")), ("picker.rs", include_str!("picker.rs")), ("shell.rs", include_str!("shell.rs"))] {
            for c in re.captures_iter(src) {
                assert!(en.contains_key(&c[1]), "{file}: key {} is not in the dictionary", &c[1]);
            }
        }
    }
}
