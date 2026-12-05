#![cfg_attr(not(test), deny(clippy::unwrap_used))]

use std::ffi::OsStr;

use anyhow::Result;

const ONENOTE_FLAGS_WITH_VALUE: &[&str] = &["--theme"];

fn needs_multi_thread_runtime<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    bitefoundry_runtime::cli::needs_multi_thread_runtime(
        args,
        ONENOTE_FLAGS_WITH_VALUE,
        bitefoundry_runtime::cli::DEFAULT_MULTI_THREAD_CMDS,
    )
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(version) = bitefoundry_runtime::cli::try_fast_help_or_version(
        &args,
        "onenote",
        env!("CARGO_PKG_VERSION"),
    ) {
        println!("{version}");
        return Ok(());
    }

    let multi_thread = needs_multi_thread_runtime(std::env::args_os());
    bitefoundry_runtime::cli::run_with_adaptive_runtime(multi_thread, move || async move {
        if let Some(res) = onenote_cli::cli::try_fast_help_or_version() {
            return res;
        }

        let _ = rustls::crypto::ring::default_provider().install_default();
        if multi_thread {
            tokio::task::spawn_blocking(onenote_cli::updater::cleanup_stale_old_binary);
        } else {
            onenote_cli::updater::cleanup_stale_old_binary();
        }
        onenote_cli::cli::run_from_env().await
    })
}

#[cfg(test)]
mod tests {
    use super::needs_multi_thread_runtime;

    #[test]
    fn detects_multi_thread_commands_only_for_tui_serve_api_and_daemon_run() {
        assert!(needs_multi_thread_runtime(["onenote"]));
        assert!(needs_multi_thread_runtime(["onenote", "--theme", "nord"]));
        assert!(needs_multi_thread_runtime(["onenote", "--theme=default"]));
        assert!(needs_multi_thread_runtime([
            "onenote", "--theme", "dracula", "tui"
        ]));
        assert!(!needs_multi_thread_runtime([
            "onenote",
            "--theme",
            "nord",
            "notebooks"
        ]));
        assert!(needs_multi_thread_runtime(["onenote", "tui"]));
        assert!(needs_multi_thread_runtime(["onenote", "serve"]));
        assert!(needs_multi_thread_runtime(["onenote", "api"]));
        assert!(!needs_multi_thread_runtime(["onenote", "mcp"]));
        assert!(!needs_multi_thread_runtime(["onenote", "mcp-server"]));
        assert!(needs_multi_thread_runtime(["onenote", "daemon", "run"]));

        for sub in ["status", "stop", "start", "restart"] {
            assert!(
                !needs_multi_thread_runtime(["onenote", "daemon", sub]),
                "daemon {sub}"
            );
        }

        for cmd in [
            "login",
            "logout",
            "whoami",
            "doctor",
            "notebooks",
            "sections",
            "pages",
            "read",
            "create-notebook",
            "create-section",
            "create",
            "append",
            "update",
            "check",
            "delete",
            "search",
            "resource",
            "sync",
            "preview-file",
            "self-update",
            "--help",
            "-h",
            "--version",
            "-V",
        ] {
            assert!(!needs_multi_thread_runtime(["onenote", cmd]), "{cmd}");
        }
    }
}
