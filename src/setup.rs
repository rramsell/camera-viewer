//! `camera-viewer setup`: interactively creates or updates the `.env` file.

use std::fmt::Write as _;
use std::io::{self, BufRead, Write};

use ring::rand::{SecureRandom, SystemRandom};

use crate::config::MIN_PASSWORD_CHARS;
use crate::uploader::MIN_TOKEN;

const DEFAULT_PATH: &str = ".env";

const KEYS: [&str; 10] = [
    "DVR_HOST",
    "DVR_USER",
    "DVR_PASS",
    "CAMERAS",
    "NAMES",
    "UI_PASSWORD",
    "TLS_HOSTS",
    "STREAM",
    "CODEC",
    "UPLOADER_TOKEN",
];

pub fn run() -> io::Result<()> {
    let path = std::env::var("SETUP_ENV_FILE").unwrap_or_else(|_| DEFAULT_PATH.to_string());
    let mut values = read_env(&path);
    let updating = !values.is_empty();

    println!();
    println!("Camera viewer setup");
    if updating {
        println!("Updating {path}. Press Enter to keep the value in [brackets].");
    } else {
        println!("Creating {path}.");
    }
    println!();

    ask(
        &mut values,
        "DVR_HOST",
        "DVR address",
        Some("192.168.1.100"),
    )?;
    ask(&mut values, "DVR_USER", "DVR username", Some("admin"))?;
    ask_secret(&mut values, "DVR_PASS", "DVR password", 1, false)?;
    ask(&mut values, "CAMERAS", "Camera channels", Some("1,2,3"))?;
    ask(
        &mut values,
        "NAMES",
        "Camera names (e.g. 1=Garage,2=Garden)",
        Some(""),
    )?;
    ask_secret(
        &mut values,
        "UI_PASSWORD",
        "Web page password",
        MIN_PASSWORD_CHARS,
        true,
    )?;

    let extra = values.get("TLS_HOSTS").map_or_else(String::new, |h| {
        h.split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty() && *h != "localhost" && *h != "127.0.0.1")
            .collect::<Vec<_>>()
            .join(",")
    });
    values.insert("TLS_HOSTS".into(), extra);
    ask(
        &mut values,
        "TLS_HOSTS",
        "Other addresses for this computer, comma-separated (LAN or Tailscale IP)",
        Some(""),
    )?;
    let hosts = values.get("TLS_HOSTS").cloned().unwrap_or_default();
    let hosts = std::iter::once("localhost,127.0.0.1")
        .chain((!hosts.is_empty()).then_some(hosts.as_str()))
        .collect::<Vec<_>>()
        .join(",");
    values.insert("TLS_HOSTS".into(), hosts);

    add_uploader_token(&mut values)?;

    write_env(&path, &values)?;
    println!();
    println!("Saved {path}. Start the viewer with `just up` (or `docker compose up -d --build`).");
    println!("To save recordings to Proton Drive, then run `just proton-login`.");
    Ok(())
}

/// The secret between the viewer and the uploader. Nobody has to know it, so it is made
/// here, also for a file from before there was an uploader.
fn add_uploader_token(values: &mut Values) -> io::Result<()> {
    let old = values.get("UPLOADER_TOKEN");
    if old.is_some_and(|t| t.len() >= MIN_TOKEN) {
        return Ok(());
    }
    let mut bytes = [0u8; 32];
    let filled = SystemRandom::new().fill(&mut bytes);
    filled.map_err(|_| io::Error::other("no random numbers available"))?;
    let token = bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    });
    values.insert("UPLOADER_TOKEN".into(), token);
    Ok(())
}

type Values = std::collections::BTreeMap<String, String>;

fn prompt(label: &str, current: &str) -> io::Result<String> {
    if current.is_empty() {
        print!("{label}: ");
    } else {
        print!("{label} [{current}]: ");
    }
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

fn ask(values: &mut Values, key: &str, label: &str, default: Option<&str>) -> io::Result<()> {
    let current = values
        .get(key)
        .cloned()
        .or_else(|| default.map(str::to_string))
        .unwrap_or_default();
    let answer = prompt(label, &current)?;
    values.insert(
        key.to_string(),
        if answer.is_empty() { current } else { answer },
    );
    Ok(())
}

fn ask_secret(
    values: &mut Values,
    key: &str,
    label: &str,
    min_chars: usize,
    confirm: bool,
) -> io::Result<()> {
    let has_current = values
        .get(key)
        .is_some_and(|v| v.chars().count() >= min_chars);
    loop {
        let hint = if has_current {
            " (Enter to keep current)"
        } else {
            ""
        };
        let first = rpassword::prompt_password(format!("{label}{hint}: "))?;
        if first.is_empty() {
            if has_current {
                return Ok(());
            }
            println!("  A value is required.");
            continue;
        }
        if first.chars().count() < min_chars {
            println!("  Use at least {min_chars} characters; a few random words work well.");
            continue;
        }
        if confirm {
            let again = rpassword::prompt_password(format!("Confirm {}: ", label.to_lowercase()))?;
            if again != first {
                println!("  Those didn't match, try again.");
                continue;
            }
        }
        values.insert(key.to_string(), first);
        return Ok(());
    }
}

pub fn read_env(path: &str) -> Values {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Values::new();
    };
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (key, raw) = line.split_once('=')?;
            Some((key.trim().to_string(), unquote(raw.trim())))
        })
        .filter(|(_, v)| !v.is_empty())
        .collect()
}

fn unquote(v: &str) -> String {
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        return v[1..v.len() - 1].to_string();
    }
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        return v[1..v.len() - 1]
            .replace("\\\"", "\"")
            .replace("$$", "$")
            .replace("\\\\", "\\");
    }
    v.to_string()
}

/// Quotes a value so Docker Compose reads it literally.
fn quote(v: &str) -> String {
    if !v.contains('\'') {
        return format!("'{v}'");
    }
    format!(
        "\"{}\"",
        v.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('$', "$$")
    )
}

/// Empties a file, or makes a new one, that only its owner can read from before anything
/// is in it. It is not replaced by another, which on Windows could have other permissions.
fn open_private(path: &str) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path)?;
    // One that was there already keeps its permissions when it is opened.
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(file)
}

fn write_env(path: &str, values: &Values) -> io::Result<()> {
    let mut out = String::new();
    for key in KEYS {
        if let Some(v) = values.get(key) {
            let _ = writeln!(out, "{key}={}", quote(v));
        }
    }
    for (key, v) in values {
        if !KEYS.contains(&key.as_str()) {
            let _ = writeln!(out, "{key}={}", quote(v));
        }
    }
    open_private(path)?.write_all(out.as_bytes())?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(dir) = std::fs::metadata(".") {
            let _ = std::os::unix::fs::chown(path, Some(dir.uid()), Some(dir.gid()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_prefers_single_quotes() {
        assert_eq!(quote("plain value"), "'plain value'");
        assert_eq!(quote("a$b\"c\\d"), "'a$b\"c\\d'");
    }

    #[test]
    fn quote_escapes_when_value_has_single_quote() {
        assert_eq!(quote("it's $5"), "\"it's $$5\"");
        assert_eq!(quote("o'\"\\"), "\"o'\\\"\\\\\"");
    }

    #[test]
    fn unquote_handles_unquoted_values() {
        assert_eq!(unquote("bare"), "bare");
        assert_eq!(unquote("'"), "'");
        assert_eq!(unquote("\""), "\"");
    }

    #[test]
    fn quote_round_trips_every_short_string() {
        let alphabet = ['\'', '"', '\\', '$', 'a', ' ', '#', '='];
        let mut strings = vec![String::new()];
        for _ in 0..4 {
            let longer: Vec<String> = strings
                .iter()
                .flat_map(|s| alphabet.iter().map(move |c| format!("{s}{c}")))
                .collect();
            for s in &longer {
                assert_eq!(&unquote(&quote(s)), s, "value {s:?} quoted as {}", quote(s));
            }
            strings = longer;
        }
    }

    #[test]
    fn env_file_round_trip() {
        let path = std::env::temp_dir().join(format!("cv-setup-{}.env", std::process::id()));
        let path = path.to_str().unwrap();
        let mut values = Values::new();
        values.insert("UI_PASSWORD".into(), "pa'ss $word \"x\"".into());
        values.insert("DVR_PASS".into(), "simple".into());
        values.insert("CAMERAS".into(), "1,2,3".into());
        values.insert("EXTRA".into(), "kept".into());
        write_env(path, &values).unwrap();

        let text = std::fs::read_to_string(path).unwrap();
        let keys: Vec<&str> = text.lines().filter_map(|l| l.split('=').next()).collect();
        assert_eq!(keys, ["DVR_PASS", "CAMERAS", "UI_PASSWORD", "EXTRA"]);
        assert_eq!(read_env(path), values);
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private_before_anything_is_in_it() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("cv-setup-private-{}", std::process::id()));
        let text = path.to_str().unwrap();
        let _ = std::fs::remove_file(&path);
        let check = || {
            let about = open_private(text).unwrap().metadata().unwrap();
            assert_eq!(
                (about.permissions().mode() & 0o777, about.len()),
                (0o600, 0)
            );
        };
        check();
        std::fs::write(&path, "UI_PASSWORD='old'").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        check();
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn an_old_file_gets_a_token_and_a_new_one_keeps_it() {
        let mut values = Values::new();
        values.insert("UI_PASSWORD".into(), "as it was".into());
        add_uploader_token(&mut values).unwrap();
        let token = values["UPLOADER_TOKEN"].clone();
        assert_eq!(token.len(), 64);
        assert_eq!(values["UI_PASSWORD"], "as it was");
        add_uploader_token(&mut values).unwrap();
        assert_eq!(values["UPLOADER_TOKEN"], token);
        values.insert("UPLOADER_TOKEN".into(), "short".into());
        add_uploader_token(&mut values).unwrap();
        assert_ne!(values["UPLOADER_TOKEN"], token, "random each time");
        assert_eq!(values["UPLOADER_TOKEN"].len(), 64);
    }

    #[test]
    fn read_env_skips_comments_blanks_and_empty_values() {
        let path = std::env::temp_dir().join(format!("cv-setup-read-{}.env", std::process::id()));
        std::fs::write(
            &path,
            "# comment\n\nDVR_HOST = 10.0.0.2 \nEMPTY=\nNAMES='1=Tool shed'\nnot a pair\n",
        )
        .unwrap();
        let values = read_env(path.to_str().unwrap());
        assert_eq!(values.len(), 2);
        assert_eq!(values["DVR_HOST"], "10.0.0.2");
        assert_eq!(values["NAMES"], "1=Tool shed");
        std::fs::remove_file(path).unwrap();
    }
}
