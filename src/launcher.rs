use std::collections::HashMap;
use std::process::{Child, Command};

use crate::config::DestinationConfig;
use crate::logger::Logger;

struct ManagedProcess {
    name: String,
    exe_path: String,
    child: Child,
}

/// 送信先ごとの外部プロセス起動・停止を管理する。
#[derive(Default)]
pub struct Launcher {
    processes: HashMap<u64, ManagedProcess>,
}

impl Launcher {
    pub fn is_running(&self, id: u64) -> bool {
        self.processes.contains_key(&id)
    }

    pub fn has_running(&self) -> bool {
        !self.processes.is_empty()
    }

    /// 終了したプロセスを検知して管理テーブルから取り除く。
    pub fn poll_exits(&mut self, logger: &Logger) {
        let mut finished = Vec::new();
        for (&id, proc) in &mut self.processes {
            match proc.child.try_wait() {
                Ok(Some(status)) => {
                    finished.push((id, format!("[{}] 終了しました ({status})", proc.name)));
                }
                Ok(None) => {}
                Err(err) => {
                    finished.push((
                        id,
                        format!("[{}] プロセス状態の取得に失敗しました: {err}", proc.name),
                    ));
                }
            }
        }
        for (id, msg) in finished {
            self.processes.remove(&id);
            logger.push(msg);
        }
    }

    pub fn start(&mut self, id: u64, cfg: &DestinationConfig, listen_port: u16, logger: &Logger) {
        if self.processes.contains_key(&id) {
            logger.push(format!("[{}] 既に起動中です", cfg.name));
            return;
        }

        let exe = cfg.exe_path.trim();
        if exe.is_empty() {
            logger.push(format!(
                "[{}] 起動失敗: exe パスが指定されていません",
                cfg.name
            ));
            return;
        }

        let args = build_args(&cfg.args_template, cfg.host.trim(), cfg.port, listen_port);
        let mut cmd = Command::new(exe);
        cmd.args(&args);

        if let Some(ref wd) = cfg.working_dir {
            let trimmed = wd.trim();
            if !trimmed.is_empty() {
                cmd.current_dir(trimmed);
            }
        }

        match cmd.spawn() {
            Ok(child) => {
                let pid = child.id();
                self.processes.insert(
                    id,
                    ManagedProcess {
                        name: cfg.name.clone(),
                        exe_path: exe.to_string(),
                        child,
                    },
                );
                logger.push(format!("[{}] 起動しました (PID: {pid}, {exe})", cfg.name));
            }
            Err(err) => {
                logger.push(format!("[{}] 起動失敗 ({exe}): {err}", cfg.name));
            }
        }
    }

    pub fn stop(&mut self, id: u64, name: &str, logger: &Logger) {
        let Some(mut proc) = self.processes.remove(&id) else {
            return;
        };

        if let Ok(Some(status)) = proc.child.try_wait() {
            logger.push(format!("[{name}] 既に終了していました ({status})"));
            return;
        }

        match proc.child.kill() {
            Ok(()) => {
                let _ = proc.child.wait();
                logger.push(format!("[{name}] 停止しました ({})", proc.exe_path));
            }
            Err(err) => {
                logger.push(format!(
                    "[{name}] 停止に失敗しました ({}): {err}",
                    proc.exe_path
                ));
            }
        }
    }
}

const SRC_IP: &str = "127.0.0.1";

/// 引数テンプレートを分割し、OscRaw 互換および従来形式のプレースホルダを置換して返す。
pub fn build_args(template: &str, host: &str, port: u16, listen_port: u16) -> Vec<String> {
    let rcv_port = port.to_string();
    let src_port = listen_port.to_string();
    let replacements = [
        ("{RcvPort}", rcv_port.as_str()),
        ("{RcvIp}", host),
        ("{SrcPort}", src_port.as_str()),
        ("{SrcIp}", SRC_IP),
        ("{port}", rcv_port.as_str()),
        ("{host}", host),
    ];

    split_args(template)
        .into_iter()
        .map(|arg| replace_placeholders(&arg, &replacements))
        .collect()
}

fn replace_placeholders(input: &str, replacements: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        if let Some((token, value)) = replacements
            .iter()
            .find(|(token, _)| rest.starts_with(token))
        {
            out.push_str(value);
            rest = &rest[token.len()..];
        } else if let Some(c) = rest.chars().next() {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// Windows パスのバックスラッシュを壊さないよう、引用符のみを扱う引数分割。
fn split_args(template: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes: Option<char> = None;
    let mut has_token = false;

    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match in_quotes {
            Some(q) => {
                if c == q {
                    in_quotes = None;
                } else if c == '\\' && q == '"' && chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    current.push(c);
                }
            }
            None => {
                if c == '"' || c == '\'' {
                    in_quotes = Some(c);
                    has_token = true;
                } else if c.is_whitespace() {
                    if has_token || !current.is_empty() {
                        args.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                } else {
                    current.push(c);
                    has_token = true;
                }
            }
        }
    }

    if has_token || !current.is_empty() {
        args.push(current);
    }
    args
}
