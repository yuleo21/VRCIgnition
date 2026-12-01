use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_LISTEN_PORT: u16 = 9000;

/// 送信先 1 件分の永続化設定。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DestinationConfig {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub enabled: bool,
    pub exe_path: String,
    pub args_template: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
}

impl Default for DestinationConfig {
    fn default() -> Self {
        Self {
            name: "送信先".to_string(),
            host: "127.0.0.1".to_string(),
            port: 9001,
            enabled: true,
            exe_path: String::new(),
            args_template: String::new(),
            working_dir: None,
        }
    }
}

/// アプリ全体の設定。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppConfig {
    pub listen_port: u16,
    pub destinations: Vec<DestinationConfig>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            listen_port: DEFAULT_LISTEN_PORT,
            destinations: Vec::new(),
        }
    }
}

pub struct LoadResult {
    pub config: AppConfig,
    pub path: PathBuf,
    pub warning: Option<String>,
}

/// exe と同じフォルダにある config.json のパスを返す。
pub fn config_file_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("config.json")))
        .unwrap_or_else(|| PathBuf::from("config.json"))
}

/// config.json を読み込む。破損時は既定設定を返し、警告文言を添える。
pub fn load_config() -> LoadResult {
    let path = config_file_path();
    match std::fs::read_to_string(&path) {
        Ok(raw) => match serde_json::from_str::<AppConfig>(&raw) {
            Ok(mut config) => {
                let mut warning = None;
                if config.listen_port == 0 {
                    config.listen_port = DEFAULT_LISTEN_PORT;
                    warning = Some(format!(
                        "受信ポート設定が不正なため既定値 ({DEFAULT_LISTEN_PORT}) を使用します"
                    ));
                }
                LoadResult {
                    config,
                    path,
                    warning,
                }
            }
            Err(err) => LoadResult {
                config: AppConfig::default(),
                path: path.clone(),
                warning: Some(format!(
                    "設定ファイルが壊れているため既定設定で起動しました ({}): {err}",
                    path.display()
                )),
            },
        },
        Err(err) if err.kind() == ErrorKind::NotFound => LoadResult {
            config: AppConfig::default(),
            path,
            warning: None,
        },
        Err(err) => LoadResult {
            config: AppConfig::default(),
            path: path.clone(),
            warning: Some(format!(
                "設定ファイルを読み込めないため既定設定で起動しました ({}): {err}",
                path.display()
            )),
        },
    }
}

pub fn save_config(path: &Path, config: &AppConfig) -> Result<(), String> {
    let json = serde_json::to_string_pretty(config)
        .map_err(|err| format!("設定のシリアライズに失敗しました: {err}"))?;
    std::fs::write(path, json)
        .map_err(|err| format!("設定ファイルの保存に失敗しました ({}): {err}", path.display()))
}
