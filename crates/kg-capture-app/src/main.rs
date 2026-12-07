#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod connection;
mod embedded_runtime;
mod lyrics_process;
mod settings;
mod state;
mod system_fonts;
mod ui;

use std::process::ExitCode;

use nsh_platform_windows::{AppOptions, AppSource, Appearance, Root, run_app};

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "kg_capture=info".into()),
        )
        .init();

    let launch_args = match lyrics_process::parse_launch_args(std::env::args()) {
        Ok(args) => args,
        Err(error) => {
            tracing::error!(%error, "invalid command line arguments");
            return ExitCode::FAILURE;
        }
    };

    let tokens = nsh_base::tokens_of(None).expect("default nsh theme should parse");

    if let Some(args) = launch_args {
        let client = match lyrics_process::LyricsWindowClient::connect(&args) {
            Ok(client) => client,
            Err(error) => {
                tracing::error!(%error, "failed to connect lyrics window process to controller");
                return ExitCode::FAILURE;
            }
        };
        ui::set_lyrics_client(client);
        let root = Root::of::<ui::LyricsApp>()
            .app_id("com.dsh0416.kg-capture.lyrics")
            .tokens(tokens);
        return run_app(
            AppSource::Rust(root),
            AppOptions {
                app_id: "com.dsh0416.kg-capture.lyrics".into(),
                title: "KG Lyrics".into(),
                appearance: Appearance::Dark,
                ..AppOptions::default()
            },
        );
    }

    let root = Root::of::<ui::ControlApp>()
        .app_id("com.dsh0416.kg-capture")
        .tokens(tokens);
    run_app(
        AppSource::Rust(root),
        AppOptions {
            app_id: "com.dsh0416.kg-capture".into(),
            title: "KG Capture".into(),
            appearance: Appearance::Dark,
            ..AppOptions::default()
        },
    )
}
