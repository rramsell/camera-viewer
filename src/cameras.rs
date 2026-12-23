//! The cameras' names, which can be changed under Admin, and starting a stream anew.
//!
//! Names are only for showing. A save keeps the name it was asked for under, so changing
//! one never touches a file that is already in Proton Drive or on its way there.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::Config;
use crate::files::Writer;
use crate::pages::harmful;
use crate::{auth, AppState};

const MAX_NAME: usize = 40;

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    names: BTreeMap<u32, String>,
}

pub struct Names {
    /// From `.env`, for cameras that have not been renamed.
    given: HashMap<u32, String>,
    changed: Mutex<BTreeMap<u32, String>>,
    writer: Writer,
}

impl Names {
    pub fn load(cfg: &Config) -> Self {
        let path = format!("{}/cameras.json", cfg.data_dir);
        let stored = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<Stored>(&text)
                .map_err(|e| {
                    eprintln!("could not understand {path}, so its names are not used: {e}")
                })
                .ok(),
            Err(_) => None,
        };
        let mut names = stored.map(|s| s.names).unwrap_or_default();
        names.retain(|_, name| clean(name).as_ref() == Some(name));
        let ids = cfg.cameras.iter();
        Names {
            given: ids.map(|&id| (id, cfg.camera_name(id))).collect(),
            changed: Mutex::new(names),
            writer: Writer::start(path, "the cameras' names"),
        }
    }

    pub fn get(&self, id: u32) -> String {
        let changed = self.changed.lock().unwrap().get(&id).cloned();
        changed
            .or_else(|| self.given.get(&id).cloned())
            .unwrap_or_else(|| format!("Camera {id}"))
    }

    /// `None` goes back to the name in `.env`.
    fn set(&self, id: u32, name: Option<String>) {
        let mut changed = self.changed.lock().unwrap();
        match name {
            Some(name) => changed.insert(id, name),
            None => changed.remove(&id),
        };
        let names = changed.clone();
        let stored = serde_json::to_string(&Stored { version: 1, names });
        self.writer.submit(stored.unwrap_or_default());
    }

    pub fn flush(&self) {
        self.writer.flush();
    }
}

/// A name without spaces around it, or `None` if it is empty, too long, or has
/// characters that could hide or reorder text around it.
fn clean(name: &str) -> Option<String> {
    let name = name.trim();
    let fine = (1..=MAX_NAME).contains(&name.chars().count()) && !name.chars().any(harmful);
    fine.then(|| name.to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewName {
    name: String,
}

fn refuse(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
}

pub async fn rename_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u32>,
    body: Result<Json<NewName>, JsonRejection>,
) -> Response {
    if !state.cfg.cameras.contains(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(Json(new)) = body else {
        return refuse(StatusCode::BAD_REQUEST, "bad_request");
    };
    let name = if new.name.trim().is_empty() {
        None
    } else {
        let Some(name) = clean(&new.name) else {
            return refuse(StatusCode::BAD_REQUEST, "bad_name");
        };
        Some(name)
    };
    if let Err(refusal) = auth::recently_proved(&state, &headers) {
        return refusal;
    }
    state.names.set(id, name);
    let names = state.names.clone();
    let _ = tokio::task::spawn_blocking(move || names.flush()).await;
    eprintln!("camera {id}: renamed");
    Json(json!({ "id": id, "name": state.names.get(id) })).into_response()
}

pub async fn restart_handler(State(state): State<AppState>, Path(id): Path<u32>) -> Response {
    if !state.cfg.cameras.contains(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let restarted = state.feeds.restart(id);
    Json(json!({ "restarted": restarted })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_could_mislead_are_refused() {
        for name in [
            "Garage",
            "Côte d’Azur",
            "<img src=x>",
            "../../--help",
            "庭 🌳",
        ] {
            assert_eq!(clean(&format!("  {name} ")).as_deref(), Some(name));
        }
        let long = "x".repeat(41);
        for name in ["", "  ", &long, "a\nb", "a\u{202e}b", "a\0b", "a\u{2028}b"] {
            assert_eq!(clean(name), None, "{name:?}");
        }
        assert!(clean(&"é".repeat(40)).is_some());
    }

    #[test]
    fn names_outlast_a_restart_and_damage() {
        let dir = std::env::temp_dir().join(format!("cv-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config::from_lookup(|key| match key {
            "CAMERAS" => Some("1,2,3".into()),
            "NAMES" => Some("1=Garage".into()),
            "DATA_DIR" => dir.to_str().map(Into::into),
            _ => None,
        });
        let names = Names::load(&cfg);
        assert_eq!([1, 2].map(|id| names.get(id)), ["Garage", "Camera 2"]);
        names.set(1, Some("Shed".into()));
        names.set(2, Some("Gate".into()));
        names.set(2, None);
        names.flush();
        let names = Names::load(&cfg);
        assert_eq!([1, 2].map(|id| names.get(id)), ["Shed", "Camera 2"]);

        let file = dir.join("cameras.json");
        let bad = "{\"version\":1,\"names\":{\"1\":\"a\\nb\",\"3\":\"Yard\"}}";
        for (text, first, third) in [(bad, "Garage", "Yard"), ("{", "Garage", "Camera 3")] {
            std::fs::write(&file, text).unwrap();
            let names = Names::load(&cfg);
            assert_eq!([1, 3].map(|id| names.get(id)), [first, third]);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
