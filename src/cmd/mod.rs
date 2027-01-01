/// `reqlog capture`：无界面启动代理并输出捕获的请求记录。
pub mod capture;
/// `reqlog init`：数据目录、CA 与系统信任的初始化。
pub mod init;
/// `reqlog reset`：移除 CA 信任安装及所有 reqlog 数据。
pub mod reset;
/// `reqlog tui` 命令入口。
pub mod tui;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::defs::AccessMode;

/// 解析命令行，运行所选命令并返回其退出码。
pub fn run() -> ExitCode {
    match run_inner() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(1)
        }
    }
}

fn run_inner() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();
    match cli.command {
        Command::Init { renew_ca } => init::run_command(renew_ca),
        Command::Tui {
            mode,
            save_session,
            upstream,
            load_session,
        } => tui::run_command(mode, save_session, upstream, load_session),
        Command::Capture {
            mode,
            upstream,
            decrypt,
            output,
            filter,
        } => capture::run_command(mode, upstream, decrypt, output, filter),
        Command::Reset => reset::run_command(),
    }
}

/// 顶层 `reqlog` 命令行参数。
#[derive(Debug, Parser)]
#[command(
    name = "reqlog",
    version,
    about = "Terminal HTTP/HTTPS capture proxy",
    arg_required_else_help = true
)]
pub struct Cli {
    /// 要运行的命令。
    #[command(subcommand)]
    pub command: Command,
}

/// 可用的顶层命令。
#[derive(Debug, Subcommand)]
pub enum Command {
    /// 初始化目录、生成 CA 并安装其信任。
    #[command(
        about = "Initialize directories, generate the CA, and install its trust.",
        long_about = "Initialize directories, generate the CA, and install its trust."
    )]
    Init {
        /// 显式重建现有 CA 文件。
        #[arg(
            long,
            help = "Rebuild existing CA files and install the new CA's trust.",
            long_help = "Rebuild existing CA files and install the new CA's trust."
        )]
        renew_ca: bool,
    },
    /// 启动代理与终端界面。
    #[command(
        about = "Start the proxy and terminal interface.",
        long_about = "Start the proxy and terminal interface."
    )]
    Tui {
        /// 本次运行的访问模式。
        #[arg(
            long,
            value_enum,
            default_value_t = AccessMode::System,
            help = "Access mode for this run.",
            long_help = "Access mode for this run."
        )]
        mode: AccessMode,
        /// 将本次会话保存到 JSONL 会话文件。
        #[arg(
            long,
            help = "Save this session to a JSONL file.",
            long_help = "Save this session to a JSONL file."
        )]
        save_session: bool,
        /// 手动指定的 HTTP 或 SOCKS5 上游代理。
        #[arg(
            long,
            value_name = "URL",
            help = "Route outbound connections through an upstream HTTP or SOCKS5 proxy.",
            long_help = "Route outbound connections through an upstream HTTP or SOCKS5 proxy, for example http://127.0.0.1:7897."
        )]
        upstream: Option<String>,
        /// 从已有会话离线加载记录。
        #[arg(
            long,
            value_name = "ID|PATH",
            help = "Open a saved session offline instead of starting the proxy.",
            long_help = "Open a saved session offline instead of starting the proxy. Accepts a session ID or unique ID prefix, 'latest' for the newest saved session, or an explicit JSONL path; --mode, --save-session and --upstream are ignored in this mode."
        )]
        load_session: Option<PathBuf>,
    },
    /// 无界面启动代理并输出捕获的请求记录。
    #[command(
        about = "Start the proxy without TUI and write captured records as JSONL.",
        long_about = "Start the proxy without entering the TUI, keep recording from startup, and write each finished request as one JSON line."
    )]
    Capture {
        /// 本次运行的访问模式。
        #[arg(
            long,
            value_enum,
            default_value_t = AccessMode::System,
            help = "Access mode for this run.",
            long_help = "Access mode for this run."
        )]
        mode: AccessMode,
        /// 手动指定的 HTTP 或 SOCKS5 上游代理。
        #[arg(
            long,
            value_name = "URL",
            help = "Route outbound connections through an upstream HTTP or SOCKS5 proxy.",
            long_help = "Route outbound connections through an upstream HTTP or SOCKS5 proxy, for example http://127.0.0.1:7897."
        )]
        upstream: Option<String>,
        /// 启用 HTTPS MITM 解密（需要 CA）。
        #[arg(
            long,
            help = "Decrypt HTTPS by MITM; without this flag CONNECT traffic is tunneled without a CA.",
            long_help = "Decrypt HTTPS by MITM using the reqlog CA. Without this flag, CONNECT traffic is forwarded as a tunnel without a CA: no CA is generated, installed, or served, and only CONNECT tunnel records are written for HTTPS. With --decrypt, the CA is generated/used and HTTPS requests and bodies are captured."
        )]
        decrypt: bool,
        /// 写入 JSONL 记录的文件路径；省略时写到标准输出。
        #[arg(
            long,
            short,
            value_name = "PATH",
            help = "Write JSONL records to a file instead of stdout.",
            long_help = "Write JSONL records to a file instead of stdout. The file is truncated on startup."
        )]
        output: Option<PathBuf>,
        /// 只输出匹配过滤条件的记录。
        #[arg(
            long,
            short = 'f',
            value_name = "EXPR",
            help = "Only output records matching the filter expression.",
            long_help = "Only output records matching the filter expression. Uses the TUI filter syntax: method:, status:, host:, url:, content:(json/xml/doc/form/text/bin/ws/tun/unknown), header:, body:, size:, duration:, state:, a bare URL substring, and ! negation; conditions are ANDed, for example \"host:api.example.com content:json method:POST\"."
        )]
        filter: Option<String>,
    },
    /// 删除所有 reqlog 数据及系统信任中的当前 CA。
    #[command(
        about = "Remove all reqlog data and the current CA from system trust.",
        long_about = "Remove all reqlog data and the current CA from system trust."
    )]
    Reset,
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::*;

    #[test]
    fn tui_defaults_to_system_mode() {
        let cli = Cli::try_parse_from(["reqlog", "tui"]).unwrap();
        let Command::Tui {
            mode, save_session, ..
        } = cli.command
        else {
            panic!("expected tui command");
        };
        assert_eq!(mode, AccessMode::System);
        assert!(!save_session);
    }

    #[test]
    fn tui_accepts_save_session_flag() {
        let cli = Cli::try_parse_from(["reqlog", "tui", "--save-session"]).unwrap();
        let Command::Tui { save_session, .. } = cli.command else {
            panic!("expected tui command");
        };
        assert!(save_session);
    }

    #[test]
    fn tui_accepts_upstream_proxy() {
        let cli =
            Cli::try_parse_from(["reqlog", "tui", "--upstream", "http://127.0.0.1:7897"]).unwrap();
        let Command::Tui { upstream, .. } = cli.command else {
            panic!("expected tui command");
        };
        assert_eq!(upstream.as_deref(), Some("http://127.0.0.1:7897"));
    }

    #[test]
    fn tui_accepts_load_session() {
        let cli = Cli::try_parse_from([
            "reqlog",
            "tui",
            "--load-session",
            "11111111-1111-4111-8111-111111111111",
        ])
        .unwrap();
        let Command::Tui { load_session, .. } = cli.command else {
            panic!("expected tui command");
        };
        assert_eq!(
            load_session.as_deref(),
            Some(std::path::Path::new("11111111-1111-4111-8111-111111111111"))
        );
    }

    #[test]
    fn tui_accepts_latest_load_session() {
        let cli = Cli::try_parse_from(["reqlog", "tui", "--load-session", "latest"]).unwrap();
        let Command::Tui { load_session, .. } = cli.command else {
            panic!("expected tui command");
        };
        assert_eq!(
            load_session.as_deref(),
            Some(std::path::Path::new("latest"))
        );
    }

    #[test]
    fn cli_help_is_english() {
        let mut command = Cli::command();
        let help = command.render_long_help().to_string();
        assert!(help.contains("Initialize directories, generate the CA"));
        assert!(help.is_ascii(), "top-level help contains non-ASCII text");

        for name in ["init", "tui", "capture", "reset"] {
            let subcommand = command.find_subcommand_mut(name).unwrap();
            let help = subcommand.render_long_help().to_string();
            assert!(help.is_ascii(), "{name} help contains non-ASCII text");
        }

        let tui = command.find_subcommand_mut("tui").unwrap();
        let help = tui.render_long_help().to_string();
        assert!(help.contains("Access mode for this run."));
        assert!(help.contains("Set and restore the system proxy."));
    }

    #[test]
    fn init_accepts_renew_flag() {
        let cli = Cli::try_parse_from(["reqlog", "init", "--renew-ca"]).unwrap();
        let Command::Init { renew_ca } = cli.command else {
            panic!("expected init command");
        };
        assert!(renew_ca);
    }

    #[test]
    fn ca_command_is_removed() {
        assert!(Cli::try_parse_from(["reqlog", "ca"]).is_err());
        assert!(Cli::try_parse_from(["reqlog", "ca", "status"]).is_err());
        assert!(Cli::try_parse_from(["reqlog", "ca", "install"]).is_err());
        assert!(Cli::try_parse_from(["reqlog", "ca", "uninstall"]).is_err());
    }

    #[test]
    fn reset_has_no_confirmation_flag() {
        let cli = Cli::try_parse_from(["reqlog", "reset"]).unwrap();
        assert!(matches!(cli.command, Command::Reset));
        assert!(Cli::try_parse_from(["reqlog", "reset", "--yes"]).is_err());
    }

    #[test]
    fn capture_defaults_and_options_parse() {
        let cli = Cli::try_parse_from(["reqlog", "capture"]).unwrap();
        let Command::Capture {
            mode,
            upstream,
            decrypt,
            output,
            filter,
        } = cli.command
        else {
            panic!("expected capture command");
        };
        assert_eq!(mode, AccessMode::System);
        assert!(upstream.is_none());
        assert!(!decrypt);
        assert!(output.is_none());
        assert!(filter.is_none());

        let cli = Cli::try_parse_from([
            "reqlog",
            "capture",
            "--mode",
            "ip",
            "--upstream",
            "http://127.0.0.1:7897",
            "--decrypt",
            "--output",
            "capture.jsonl",
            "--filter",
            "host:api.example.com method:POST",
        ])
        .unwrap();
        let Command::Capture {
            mode,
            upstream,
            decrypt,
            output,
            filter,
        } = cli.command
        else {
            panic!("expected capture command");
        };
        assert_eq!(mode, AccessMode::Ip);
        assert_eq!(upstream.as_deref(), Some("http://127.0.0.1:7897"));
        assert!(decrypt);
        assert_eq!(
            output.as_deref(),
            Some(std::path::Path::new("capture.jsonl"))
        );
        assert_eq!(filter.as_deref(), Some("host:api.example.com method:POST"));
        assert!(Cli::try_parse_from(["reqlog", "capture", "--save-session"]).is_err());
    }

    #[test]
    fn view_command_is_removed() {
        assert!(Cli::try_parse_from(["reqlog", "view"]).is_err());
        assert!(Cli::try_parse_from(["reqlog", "view", "--mode", "ip"]).is_err());
    }
}
