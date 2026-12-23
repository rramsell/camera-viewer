use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Quality {
    Main,
    Sub,
}

impl Quality {
    pub fn path_index(self) -> u8 {
        match self {
            Quality::Main => 0,
            Quality::Sub => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Quality::Main => "HD",
            Quality::Sub => "low-res",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "main" | "0" => Some(Quality::Main),
            "sub" | "1" => Some(Quality::Sub),
            _ => None,
        }
    }
}

/// Shortest web password that `setup` and the server accept.
pub const MIN_PASSWORD_CHARS: usize = 12;

pub struct Config {
    pub dvr_host: String,
    /// For recordings. Live view always uses the RTSP port, 554.
    pub dvr_port: u16,
    pub dvr_user: String,
    pub dvr_pass: String,
    pub cameras: Vec<u32>,
    pub names: HashMap<u32, String>,
    pub default_quality: Quality,
    pub codec: String,
    pub ui_password: String,
    pub port: u16,
    pub data_dir: String,
    pub tls_hosts: Vec<String>,
    /// Host and port of the uploader, and the secret it shares with the viewer.
    pub uploader: String,
    pub uploader_token: String,
    /// A folder in memory, for the file of a save. Without one nothing is saved, so that
    /// no video ever ends up on a disk by accident.
    pub spool: String,
}

impl Config {
    pub fn from_env() -> Self {
        let cfg = Self::from_lookup(|key| std::env::var(key).ok());
        if cfg.dvr_pass.is_empty() {
            eprintln!("warning: DVR_PASS is not set; the DVR will reject stream requests");
        }
        if cfg.ui_password.is_empty() {
            eprintln!("error: UI_PASSWORD is not set; run `just setup` first");
            std::process::exit(1);
        }
        if cfg.ui_password.chars().count() < MIN_PASSWORD_CHARS {
            eprintln!(
                "error: UI_PASSWORD is shorter than {MIN_PASSWORD_CHARS} characters; run `just setup` to choose a longer one"
            );
            std::process::exit(1);
        }
        cfg
    }

    /// Builds the configuration from `lookup`, which returns a variable's raw value.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let var = |key: &str, default: &str| {
            lookup(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| default.to_string())
        };
        Config {
            dvr_host: var("DVR_HOST", "192.168.1.100"),
            dvr_port: var("DVR_PORT", "9000").parse().unwrap_or(9000),
            dvr_user: var("DVR_USER", "admin"),
            dvr_pass: var("DVR_PASS", ""),
            cameras: var("CAMERAS", "1,2,3")
                .split(',')
                .filter_map(|s| s.trim().parse().ok())
                .collect(),
            names: parse_names(&var("NAMES", "")),
            default_quality: Quality::parse(&var("STREAM", "main")).unwrap_or(Quality::Main),
            codec: var("CODEC", "avc1.640028"),
            ui_password: var("UI_PASSWORD", ""),
            port: var("PORT", "47654").parse().unwrap_or(47654),
            data_dir: var("DATA_DIR", "/data"),
            tls_hosts: list(&var("TLS_HOSTS", "localhost,127.0.0.1")),
            uploader: var("UPLOADER", "uploader:47655"),
            uploader_token: var("UPLOADER_TOKEN", ""),
            spool: var("SPOOL_DIR", ""),
        }
    }

    pub fn camera_name(&self, cam: u32) -> String {
        self.names
            .get(&cam)
            .cloned()
            .unwrap_or_else(|| format!("Camera {cam}"))
    }
}

fn list(s: &str) -> Vec<String> {
    s.split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Parses `1=Garage,2=Garden`.
pub fn parse_names(s: &str) -> HashMap<u32, String> {
    s.split(',')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((k.trim().parse().ok()?, v.trim().to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(vars: &[(&str, &str)]) -> Config {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        Config::from_lookup(|k| map.get(k).cloned())
    }

    #[test]
    fn defaults() {
        let c = cfg(&[]);
        assert_eq!(c.dvr_host, "192.168.1.100");
        assert_eq!(c.dvr_port, 9000);
        assert_eq!(c.dvr_user, "admin");
        assert_eq!(c.dvr_pass, "");
        assert_eq!(c.cameras, vec![1, 2, 3]);
        assert_eq!(c.default_quality, Quality::Main);
        assert_eq!(c.codec, "avc1.640028");
        assert_eq!(c.port, 47654);
        assert_eq!(c.data_dir, "/data");
        assert_eq!(c.tls_hosts, vec!["localhost", "127.0.0.1"]);
    }

    #[test]
    fn values_are_trimmed_and_blank_means_default() {
        let c = cfg(&[("DVR_HOST", "  10.0.0.5 "), ("DVR_USER", "   ")]);
        assert_eq!(c.dvr_host, "10.0.0.5");
        assert_eq!(c.dvr_user, "admin");
    }

    #[test]
    fn cameras_skip_invalid_entries() {
        assert_eq!(cfg(&[("CAMERAS", "1, 3,x,,4")]).cameras, vec![1, 3, 4]);
    }

    #[test]
    fn port_falls_back_when_invalid() {
        assert_eq!(cfg(&[("PORT", "8443")]).port, 8443);
        assert_eq!(cfg(&[("PORT", "abc")]).port, 47654);
        assert_eq!(cfg(&[("PORT", "70000")]).port, 47654);
    }

    #[test]
    fn stream_quality() {
        assert_eq!(cfg(&[("STREAM", "sub")]).default_quality, Quality::Sub);
        assert_eq!(cfg(&[("STREAM", "1")]).default_quality, Quality::Sub);
        assert_eq!(cfg(&[("STREAM", "bogus")]).default_quality, Quality::Main);
    }

    #[test]
    fn tls_hosts_drop_blanks() {
        assert_eq!(cfg(&[("TLS_HOSTS", " a, ,b ")]).tls_hosts, vec!["a", "b"]);
    }

    #[test]
    fn names() {
        let names = parse_names("1=Garage, 2 = Tool shed ,x=Bad,3,=4");
        assert_eq!(names.len(), 2);
        assert_eq!(names[&1], "Garage");
        assert_eq!(names[&2], "Tool shed");
        let c = cfg(&[("NAMES", "1=Garage")]);
        assert_eq!(c.camera_name(1), "Garage");
        assert_eq!(c.camera_name(3), "Camera 3");
    }

    #[test]
    fn quality_parse_and_paths() {
        for q in [Quality::Main, Quality::Sub] {
            assert_eq!(Quality::parse(&q.path_index().to_string()), Some(q));
        }
        assert_eq!(Quality::parse("main"), Some(Quality::Main));
        assert_eq!(Quality::parse("MAIN"), None);
        assert_eq!(Quality::Main.label(), "HD");
        assert_eq!(Quality::Sub.label(), "low-res");
    }
}
