use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub theme: String,
    pub default_out_dir: String,
    pub fast_only: bool,
    pub outer_first: bool,
    pub speed_sweep: bool,
    pub salvage_raw: bool,
    pub infinite: bool,
    pub retries: u32,
    pub stop_after_stale: u32,
    pub cooldown_secs: u64,
    pub auto_report: bool,
    pub auto_hash: bool,
    pub beep_enabled: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: "dark".into(),
            default_out_dir: String::new(),
            fast_only: true,
            outer_first: false,
            speed_sweep: true,
            salvage_raw: false,
            infinite: false,
            retries: 10,
            stop_after_stale: 3,
            cooldown_secs: 15,
            auto_report: true,
            auto_hash: true,
            beep_enabled: true,
        }
    }
}

pub fn config_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.trim().is_empty() {
                return PathBuf::from(appdata).join("DiscReaper").join("config.ini");
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("DiscReaper")
                    .join("config.ini");
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("discreaper").join("config.ini");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join(".config")
                    .join("discreaper")
                    .join("config.ini");
            }
        }
    }
    PathBuf::from("discreaper.ini")
}

impl AppConfig {
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }

    pub fn save(&self) {
        let _ = self.save_to(&config_path());
    }

    pub fn load_from(path: &Path) -> Self {
        let mut cfg = Self::default();
        let Ok(text) = fs::read_to_string(path) else {
            return cfg;
        };
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                "theme" => cfg.theme = val.to_string(),
                "default_out_dir" => cfg.default_out_dir = val.to_string(),
                "fast_only" => cfg.fast_only = parse_bool(val, cfg.fast_only),
                "outer_first" => cfg.outer_first = parse_bool(val, cfg.outer_first),
                "speed_sweep" => cfg.speed_sweep = parse_bool(val, cfg.speed_sweep),
                "salvage_raw" => cfg.salvage_raw = parse_bool(val, cfg.salvage_raw),
                "infinite" => cfg.infinite = parse_bool(val, cfg.infinite),
                "retries" => cfg.retries = val.parse().unwrap_or(cfg.retries),
                "stop_after_stale" => {
                    cfg.stop_after_stale = val.parse().unwrap_or(cfg.stop_after_stale)
                }
                "cooldown_secs" => cfg.cooldown_secs = val.parse().unwrap_or(cfg.cooldown_secs),
                "auto_report" => cfg.auto_report = parse_bool(val, cfg.auto_report),
                "auto_hash" => cfg.auto_hash = parse_bool(val, cfg.auto_hash),
                "beep_enabled" => cfg.beep_enabled = parse_bool(val, cfg.beep_enabled),
                _ => {}
            }
        }
        cfg
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let body = format!(
            "# DiscReaper settings\n\
             theme={}\n\
             default_out_dir={}\n\
             fast_only={}\n\
             outer_first={}\n\
             speed_sweep={}\n\
             salvage_raw={}\n\
             infinite={}\n\
             retries={}\n\
             stop_after_stale={}\n\
             cooldown_secs={}\n\
             auto_report={}\n\
             auto_hash={}\n\
             beep_enabled={}\n",
            self.theme,
            self.default_out_dir,
            self.fast_only,
            self.outer_first,
            self.speed_sweep,
            self.salvage_raw,
            self.infinite,
            self.retries,
            self.stop_after_stale,
            self.cooldown_secs,
            self.auto_report,
            self.auto_hash,
            self.beep_enabled
        );
        fs::write(path, body)
    }
}

fn parse_bool(s: &str, fallback: bool) -> bool {
    match s.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => true,
        "false" | "0" | "no" => false,
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_persists_fields() {
        let dir = std::env::temp_dir().join("discreaper_cfg_test");
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("config.ini");

        let mut cfg = AppConfig::default();
        cfg.theme = "dark".into();
        cfg.default_out_dir = r"D:\Rescue".into();
        cfg.retries = 25;
        cfg.beep_enabled = false;
        cfg.save_to(&p).unwrap();

        let loaded = AppConfig::load_from(&p);
        assert_eq!(loaded.theme, "dark");
        assert_eq!(loaded.default_out_dir, r"D:\Rescue");
        assert_eq!(loaded.retries, 25);
        assert!(!loaded.beep_enabled);
        let _ = fs::remove_dir_all(&dir);
    }
}
