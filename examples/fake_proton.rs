//! Stands in for Proton's `proton-drive` in tests. It keeps names, sizes and hashes of
//! what it is given in `fake.json`, never the contents, and misbehaves on request.
//! Anything it is asked that the real tool would not understand, or that the uploader
//! must never ask, is an error.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY};
use serde_json::{json, Value};

struct Drive {
    path: PathBuf,
    state: Value,
}

impl Drive {
    fn open() -> Self {
        let dir = std::env::var_os("PROTON_DRIVE_CACHE_DIR").expect("a cache folder is set");
        let path = Path::new(&dir).join("fake.json");
        let state = Value::Null;
        Drive { path, state }
    }

    /// Changes the newest state. Others may do so too, such as the test, so each waits
    /// for its turn. Whoever died in theirs is not waited for long.
    fn change<T>(&mut self, change: impl FnOnce(&mut Value) -> T) -> T {
        let lock = self.path.with_extension("lock");
        for _ in 0..200 {
            if std::fs::create_dir(&lock).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let text = std::fs::read_to_string(&self.path).unwrap_or_else(|_| "{}".into());
        self.state = serde_json::from_str(&text).expect("valid state");
        let result = change(&mut self.state);
        let tmp = self.path.with_extension(format!("{}", std::process::id()));
        std::fs::write(&tmp, self.state.to_string()).unwrap();
        std::fs::rename(&tmp, &self.path).unwrap();
        let _ = std::fs::remove_dir(&lock);
        result
    }

    fn push(&mut self, list: &str, item: Value) {
        self.change(|state| {
            if !state[list].is_array() {
                state[list] = json!([]);
            }
            state[list].as_array_mut().unwrap().push(item);
        });
    }

    /// How to behave this time.
    fn next_behaviour(&mut self) -> String {
        self.change(|state| {
            let list = state["uploads"].as_array_mut();
            let next = list.filter(|l| !l.is_empty()).map(|l| l.remove(0));
            next.and_then(|v| Some(v.as_str()?.to_string()))
                .unwrap_or_default()
        })
    }
}

fn fail(text: &str) -> ! {
    eprintln!("{text}");
    std::process::exit(1)
}

fn summary(sent: u64, skipped: u64, error: Option<&str>) {
    let failures: Vec<_> = error
        .iter()
        .map(|e| json!({"name": "x", "error": e}))
        .collect();
    let line = json!({
        "transferredItems": u64::from(sent > 0), "transferredBytes": sent,
        "skippedItems": skipped, "failedItems": failures.len(), "failures": failures,
    });
    println!("{line}");
    if error.is_some() {
        fail("1 item(s) failed to upload");
    }
}

fn upload(drive: &mut Drive, file: &str) {
    let behaviour = drive.next_behaviour();
    let failure = match behaviour.as_str() {
        "full" => Some("ValidationError: Storage quota exceeded"),
        "rate_limited" => {
            Some("RateLimitedError: Too many server requests, please try again later")
        }
        "network" => {
            Some("ConnectionError: Unable to connect. Is the computer able to access the url?")
        }
        "unknown" => {
            Some("TypeError: undefined is not an object, see https://example.invalid/#secret")
        }
        "signed_out" => {
            drive.change(|state| state["signed_out"] = json!(true));
            fail("You need to login first")
        }
        "hang" => {
            std::thread::sleep(Duration::from_secs(600));
            None
        }
        "killed" => std::process::abort(),
        _ => None,
    };
    if failure.is_some() {
        summary(0, 0, failure);
    }
    let name = Path::new(file).file_name().unwrap().to_str().unwrap();
    let data = std::fs::read(file).expect("the file is there");
    assert_eq!(&data[4..8], b"ftyp", "it is an MP4");
    let find = |what: &[u8]| data.windows(4).position(|w| w == what);
    assert!(
        find(b"moov") < find(b"mdat"),
        "it can be played while loading"
    );
    let sha1 = digest(&SHA1_FOR_LEGACY_USE_ONLY, &data);
    let sha1: String = sha1.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    // As the real one does with "skip": whatever has this name stays as it is.
    if drive.state["files"][name].is_object() {
        summary(0, 1, None);
        return;
    }
    let size = match behaviour.as_str() {
        "wrong_size" => data.len() as u64 - 1,
        _ => data.len() as u64,
    };
    // The number of pictures is in the third field of this box.
    let count = find(b"stsz").map(|at| data[at + 12..at + 16].try_into().unwrap());
    let frames = count.map(u32::from_be_bytes);
    let file = json!({"size": size, "sha1": sha1, "frames": frames});
    drive.change(|state| state["files"][name] = file);
    if behaviour == "crash_after" {
        std::process::abort();
    }
    summary(size, 0, None);
}

fn main() {
    let mut drive = Drive::open();
    let args: Vec<String> = std::env::args().skip(1).collect();
    drive.push("calls", json!(args));
    if std::env::vars().any(|(key, _)| key.contains("UPLOADER") || key.contains("DVR")) {
        drive.push("leaks", json!("the environment"));
    }
    if drive.state["signed_out"] == true {
        fail("You need to login first");
    }
    if drive.state["offline"] == true {
        fail("Unable to connect. Is the computer able to access the url?");
    }
    let node = |kind: &str, name: &str, size: Option<u64>| {
        let revision =
            size.map(|s| json!({"state": "active", "storageSize": s + 99, "claimedSize": s}));
        println!(
            "{}",
            json!({"uid": "v~n", "name": {"ok": true, "value": name}, "type": kind, "activeRevision": revision})
        );
    };
    const FOLDER: &str = "security_camera_footage";
    let has_folder = drive.state["folder"] == true;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["filesystem", "info", "--json", "/my-files"] => node("folder", "My files", None),
        ["filesystem", "create-folder", "--json", "/my-files", FOLDER] => {
            if has_folder {
                fail("A file or folder with that name already exists");
            }
            drive.change(|state| state["folder"] = json!(true));
            node("folder", FOLDER, None);
        }
        ["filesystem", "upload", "--json", "--skip-thumbnails", "--file-conflict-strategy", "skip", file, "/my-files/security_camera_footage"] =>
        {
            if !has_folder {
                fail(&format!("Node not found: {FOLDER}"));
            }
            upload(&mut drive, file);
        }
        ["filesystem", "info", "--json", path] => {
            let name = path.strip_prefix("/my-files/security_camera_footage/");
            let name = name.unwrap_or_else(|| fail("Path is not supported"));
            match drive.state["files"][name]["size"].as_u64() {
                Some(size) => node("file", name, Some(size)),
                None => fail(&format!("Node not found: {name}")),
            }
        }
        _ => {
            drive.push("leaks", json!("a command that is not allowed"));
            fail("Unknown command");
        }
    }
}
