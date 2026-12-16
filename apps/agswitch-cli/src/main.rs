use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use agswitch_engine::{Engine, EngineDefaults, ProcessPort, TranscriptPort};
use agswitch_integrations::{
    OsProcessAdapter, OsTranscriptAdapter, OsWorkspaceLinkAdapter, SystemClockAdapter,
    default_antigravity_bin_path, default_data_dir, default_profiles_root_dir,
    discover_agy_cli_binary, exec_cli_launch_spec, primary_home_dir, sandbox,
};
use agswitch_primitives::{AccountTier, RuntimeOs};
use agswitch_spec::{
    AddAccountInput, CallerContext, CommandRequest, CommandResponse, DeleteAccountInput,
};
use agswitch_store::JsonFileStore;
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "agswitch-cli",
    version,
    about = "Cross-platform Antigravity multi-account switcher CLI (macOS & Windows)"
)]
struct Cli {
    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    json: bool,

    /// Run in safe isolated sandbox mode (simulated processes, zero real Antigravity impact)
    #[arg(long, global = true)]
    sandbox: bool,

    /// Optional custom sandbox directory (implies --sandbox)
    #[arg(long, global = true)]
    sandbox_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Show active session, telemetry, and all configured accounts
    Status,
    /// List configured accounts
    List,
    /// Switch to the next available profile (skips paused profiles)
    Next,
    /// Switch active Antigravity session to a specific account ID
    Switch { profile_id: String },
    /// Open or focus an account alongside currently running sessions
    Open { profile_id: String },
    /// Gracefully stop a running account instance and its orphan sidecars
    Stop { profile_id: String },
    /// Add a new isolated profile vault
    Add {
        name: String,
        #[arg(long, default_value = "")]
        subtitle: String,
        #[arg(long)]
        tier: Option<String>,
        #[arg(long, default_value_t = false)]
        shared_chats: bool,
        #[arg(long, default_value_t = false)]
        open_sign_in: bool,
    },
    /// Toggle a local 5-hour pause reminder for a profile
    Cooldown { profile_id: String },
    /// Enable or disable shared chats/skills links for an isolated account
    Share {
        profile_id: String,
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Remove or hide an account (pass --delete-disk --yes to remove local vault folder)
    Delete {
        profile_id: String,
        #[arg(long, default_value_t = false)]
        delete_disk: bool,
        #[arg(long, default_value_t = false)]
        yes: bool,
    },
    /// Restore hidden primary OS profile slot
    RestoreDefault,
    /// Run or switch the official `agy` CLI independently of the Antigravity Desktop App
    Cli {
        #[command(subcommand)]
        action: CliAction,
    },
    /// Show recent centralized engine audit entries
    Audit {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Debug, Subcommand)]
enum CliAction {
    /// Set the active default profile used by `agswitch cli run` (independent of Desktop App)
    Use { profile_id: String },
    /// Launch the official `agy` CLI under the active CLI profile (or `--profile <id>`)
    Run {
        #[arg(long, short = 'p')]
        profile: Option<String>,
        /// Arguments forwarded verbatim to `agy` (pass after `--`)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Sign in to the official `agy` CLI for a specific profile (or active CLI profile)
    Login {
        #[arg(long, short = 'p')]
        profile: Option<String>,
        #[arg(long, default_value_t = false)]
        no_browser: bool,
    },
    /// Sign out of the official `agy` CLI for a specific profile (or active CLI profile)
    Logout {
        #[arg(long, short = 'p')]
        profile: Option<String>,
    },
    /// Check official `agy login --status` for a specific profile (or active CLI profile)
    Status {
        #[arg(long, short = 'p')]
        profile: Option<String>,
    },
    /// Show official `agy usage` quota for a specific profile (or active CLI profile)
    Usage {
        #[arg(long, short = 'p')]
        profile: Option<String>,
    },
    /// Print a zsh/bash helper function (`agys`) wired to AGY Swap's active CLI profile
    ShellInit,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let use_sandbox = cli.sandbox || cli.sandbox_dir.is_some();

    let primary_home = primary_home_dir();
    let engine = if use_sandbox {
        let base = cli.sandbox_dir.unwrap_or_else(sandbox::default_sandbox_dir);
        let paths = match sandbox::ensure_seeded(&base) {
            Ok(p) => p,
            Err(err) => {
                eprintln!("sandbox init error: {err}");
                return ExitCode::FAILURE;
            }
        };
        let proc_adapter: Arc<dyn ProcessPort> =
            Arc::new(sandbox::SandboxProcessAdapter::new(paths.running_state_file));
        let tx_adapter: Arc<dyn TranscriptPort> = Arc::new(sandbox::SandboxTranscriptAdapter);
        Engine::new(
            EngineDefaults {
                profiles_root_dir: paths.profiles_root.to_string_lossy().into_owned(),
                antigravity_bin_path: "/sandbox/Antigravity".to_owned(),
                runtime_os: RuntimeOs::current(),
            },
            Arc::new(JsonFileStore::new(paths.data_dir)),
            proc_adapter,
            Arc::new(OsWorkspaceLinkAdapter::new(paths.fake_home)),
            tx_adapter,
            Arc::new(SystemClockAdapter),
        )
    } else {
        let data_dir = default_data_dir();
        let profiles_root = default_profiles_root_dir(&data_dir);
        Engine::new(
            EngineDefaults {
                profiles_root_dir: profiles_root.to_string_lossy().into_owned(),
                antigravity_bin_path: default_antigravity_bin_path(),
                runtime_os: RuntimeOs::current(),
            },
            Arc::new(JsonFileStore::new(data_dir)),
            Arc::new(OsProcessAdapter::new()),
            Arc::new(OsWorkspaceLinkAdapter::new(primary_home.clone())),
            Arc::new(OsTranscriptAdapter::new(primary_home.clone())),
            Arc::new(SystemClockAdapter),
        )
    };

    if let Commands::Cli { action } = cli.command {
        return handle_cli_command(&engine, action, &primary_home, cli.json).await;
    }

    let (request, caller) = match cli.command {
        Commands::Status | Commands::List => {
            (CommandRequest::GetDashboard, CallerContext::local_interactive())
        }
        Commands::Next => (CommandRequest::SwitchNext, CallerContext::local_interactive()),
        Commands::Switch { profile_id } => (
            CommandRequest::SwitchToProfile { profile_id },
            CallerContext::local_interactive(),
        ),
        Commands::Open { profile_id } => (
            CommandRequest::OpenAlongside { profile_id },
            CallerContext::local_interactive(),
        ),
        Commands::Stop { profile_id } => (
            CommandRequest::StopProfile { profile_id },
            CallerContext::local_interactive(),
        ),
        Commands::Add {
            name,
            subtitle,
            tier,
            shared_chats,
            open_sign_in,
        } => {
            let tier_override = tier.as_deref().and_then(AccountTier::parse_opt);
            (
                CommandRequest::AddAccount(AddAccountInput {
                    display_name: name,
                    subtitle,
                    accent_hex: None,
                    tier_override,
                    share_chats_and_skills: shared_chats,
                    open_and_sign_in: open_sign_in,
                }),
                CallerContext::local_interactive(),
            )
        }
        Commands::Cooldown { profile_id } => (
            CommandRequest::ToggleCooldown { profile_id },
            CallerContext::local_interactive(),
        ),
        Commands::Share {
            profile_id,
            enabled,
        } => (
            CommandRequest::SetSharedChats {
                profile_id,
                enabled,
            },
            CallerContext::local_interactive(),
        ),
        Commands::Delete {
            profile_id,
            delete_disk,
            yes,
        } => (
            CommandRequest::DeleteAccount(DeleteAccountInput {
                profile_id,
                delete_disk_directory: delete_disk,
            }),
            if yes {
                CallerContext::local_confirmed()
            } else {
                CallerContext::local_interactive()
            },
        ),
        Commands::RestoreDefault => (
            CommandRequest::RestoreDefault,
            CallerContext::local_interactive(),
        ),
        Commands::Cli { .. } => return ExitCode::SUCCESS,
        Commands::Audit { limit } => (
            CommandRequest::ListAudit { limit },
            CallerContext::local_interactive(),
        ),
    };

    match engine.execute(request, caller).await {
        Ok(resp) => {
            if cli.json {
                match serde_json::to_string_pretty(&resp) {
                    Ok(json) => println!("{json}"),
                    Err(e) => {
                        eprintln!("json serialization error: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                print_human(&resp);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if cli.json {
                if let Ok(json) = serde_json::to_string_pretty(&err) {
                    eprintln!("{json}");
                } else {
                    eprintln!("{err}");
                }
            } else {
                eprintln!("error: {err}");
            }
            ExitCode::FAILURE
        }
    }
}

async fn handle_cli_command(
    engine: &Engine,
    action: CliAction,
    primary_home: &std::path::Path,
    json: bool,
) -> ExitCode {
    match action {
        CliAction::ShellInit => {
            println!(
                "# Add to ~/.zshrc or ~/.bashrc to run `agy` CLI under AGY Swap's active CLI profile\n\
                 # while keeping your Antigravity Desktop App on a separate profile:\n\
                 agys() {{ agswitch cli run -- \"$@\"; }}\n\
                 # Optional: override `agy` directly to follow AGY Swap's CLI profile:\n\
                 # agy() {{ agswitch cli run -- \"$@\"; }}"
            );
            ExitCode::SUCCESS
        }
        CliAction::Use { profile_id } => {
            match engine
                .execute(
                    CommandRequest::SetCliProfile { profile_id },
                    CallerContext::local_interactive(),
                )
                .await
            {
                Ok(resp) => {
                    if json {
                        match serde_json::to_string_pretty(&resp) {
                            Ok(s) => println!("{s}"),
                            Err(e) => {
                                eprintln!("json serialization error: {e}");
                                return ExitCode::FAILURE;
                            }
                        }
                    } else {
                        print_human(&resp);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        CliAction::Run { profile, args } => {
            run_agy_for_profile(engine, primary_home, profile, args, json).await
        }
        CliAction::Login {
            profile,
            no_browser,
        } => {
            let mut args = vec!["login".to_owned()];
            if no_browser {
                args.push("--no-browser".to_owned());
            }
            run_agy_for_profile(engine, primary_home, profile, args, json).await
        }
        CliAction::Logout { profile } => {
            run_agy_for_profile(engine, primary_home, profile, vec!["logout".to_owned()], json)
                .await
        }
        CliAction::Status { profile } => {
            run_agy_for_profile(
                engine,
                primary_home,
                profile,
                vec!["login".to_owned(), "--status".to_owned()],
                json,
            )
            .await
        }
        CliAction::Usage { profile } => {
            let mut args = vec!["usage".to_owned()];
            if json {
                args.push("--json".to_owned());
            }
            run_agy_for_profile(engine, primary_home, profile, args, false).await
        }
    }
}

async fn run_agy_for_profile(
    engine: &Engine,
    primary_home: &std::path::Path,
    profile_id: Option<String>,
    args: Vec<String>,
    print_spec_json: bool,
) -> ExitCode {
    let Some(agy_bin) = discover_agy_cli_binary(primary_home) else {
        eprintln!(
            "error: Antigravity CLI ('agy') not found in ~/.local/bin, Homebrew, or PATH. \
             Install it first or set AGSWITCH_AGY_CLI_BIN."
        );
        return ExitCode::FAILURE;
    };

    let resp = match engine
        .execute(
            CommandRequest::ResolveCliLaunch {
                profile_id,
                args,
                agy_cli_bin_path: agy_bin,
            },
            CallerContext::local_interactive(),
        )
        .await
    {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    if print_spec_json {
        if let Ok(s) = serde_json::to_string_pretty(&resp) {
            println!("{s}");
        }
        return ExitCode::SUCCESS;
    }

    match resp {
        CommandResponse::CliLaunchReady { spec, .. } => match exec_cli_launch_spec(&spec) {
            Ok(code) => u8::try_from(code).map_or(ExitCode::FAILURE, ExitCode::from),
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        _ => ExitCode::FAILURE,
    }
}

fn print_human(resp: &CommandResponse) {
    match resp {
        CommandResponse::Dashboard(d) => {
            let active = if d.active_names.is_empty() {
                "No window open".to_owned()
            } else {
                d.active_names.join(", ")
            };
            println!("Active: {active}");
            println!(
                "CLI (agy): {} ({})",
                d.active_cli_profile_name.as_deref().unwrap_or("none"),
                d.active_cli_profile_id.as_deref().unwrap_or("-")
            );
            println!(
                "Binary: {} ({})",
                d.antigravity_bin_path,
                if d.antigravity_bin_exists {
                    "found"
                } else {
                    "MISSING"
                }
            );
            println!(
                "Next ready: {} | 24h: {} tok | Weekly (7d): {} tok ({} prompts) | Context: {:.0}%",
                d.next_account_name.as_deref().unwrap_or("none"),
                agswitch_domain::format_tokens(d.total_tokens_24h),
                agswitch_domain::format_tokens(d.total_tokens_7d),
                d.total_turns_7d,
                d.context_budget_percent,
            );
            println!(
                "Models (7d): Gemini {}x ({}) | Claude {}x ({}) | GPT {}x ({})",
                d.models_7d.gemini_calls_7d,
                agswitch_domain::format_tokens(d.models_7d.gemini_tokens_7d),
                d.models_7d.claude_calls_7d,
                agswitch_domain::format_tokens(d.models_7d.claude_tokens_7d),
                d.models_7d.gpt_calls_7d,
                agswitch_domain::format_tokens(d.models_7d.gpt_tokens_7d),
            );
            println!("\nAccounts ({}):", d.accounts.len());
            for a in &d.accounts {
                let state = if a.is_running {
                    "RUNNING"
                } else if a.is_on_cooldown {
                    "COOLDOWN"
                } else if !a.is_authenticated {
                    "UNAUTH"
                } else {
                    "READY"
                };
                let timer_txt = if a.reset_label.is_empty() {
                    "ready".to_owned()
                } else {
                    format!("reset {}", a.reset_label)
                };
                let cli_tag = if a.is_cli_active { " [CLI]" } else { "" };
                println!(
                    "  - [{state:<8}] {:<18} ({}) | {} | {} | 5h: {}x ({timer_txt}) | 7d: {}x (G:{} C:{} GPT:{}){cli_tag}",
                    a.display_name,
                    a.id,
                    a.tier.badge(),
                    if a.is_shared_chats { "shared" } else { "isolated" },
                    a.steps_5h,
                    a.steps_7d,
                    a.models.gemini_calls_7d,
                    a.models.claude_calls_7d,
                    a.models.gpt_calls_7d,
                );
            }
        }
        CommandResponse::Switched {
            target_name,
            closed_count,
            ..
        } => {
            println!("Switched active account to '{target_name}' (closed {closed_count} window(s))");
        }
        CommandResponse::OpenedAlongside {
            target_name,
            focused_existing,
            ..
        } => {
            if *focused_existing {
                println!("Focused running window for '{target_name}'");
            } else {
                println!("Opened '{target_name}' alongside active sessions");
            }
        }
        CommandResponse::Stopped {
            profile_id,
            closed_count,
        } => {
            println!("Stopped '{profile_id}' ({closed_count} window(s))");
        }
        CommandResponse::AccountSaved(p) => {
            println!("Saved account '{}' ({})", p.display_name, p.id);
        }
        CommandResponse::AccountRemoved {
            profile_id,
            hid_default,
            deleted_disk,
        } => {
            if *hid_default {
                println!("Hid primary profile '{profile_id}' (files untouched)");
            } else if *deleted_disk {
                println!("Removed '{profile_id}' and deleted local login vault");
            } else {
                println!("Removed '{profile_id}' from list (local vault kept)");
            }
        }
        CommandResponse::CooldownToggled {
            profile_id,
            is_on_cooldown,
        } => {
            println!(
                "Cooldown for '{profile_id}': {}",
                if *is_on_cooldown { "ACTIVE (5h)" } else { "CLEARED" }
            );
        }
        CommandResponse::SharedChatsUpdated {
            profile_id,
            enabled,
        } => {
            println!(
                "Shared chats for '{profile_id}': {}",
                if *enabled { "ENABLED" } else { "DISABLED" }
            );
        }
        CommandResponse::LoginReset { profile_id } => {
            println!("Reset login vault for '{profile_id}'");
        }
        CommandResponse::CliProfileUpdated {
            profile_id,
            profile_name,
        } => {
            println!("Active agy CLI profile set to '{profile_name}' ({profile_id})");
        }
        CommandResponse::CliLaunchReady {
            profile_id,
            profile_name,
            spec,
        } => {
            println!(
                "CLI launch ready for '{profile_name}' ({profile_id}): {} {}",
                spec.exe_path,
                spec.arguments.join(" ")
            );
        }
        CommandResponse::AuditLog(entries) => {
            if entries.is_empty() {
                println!("No audit entries recorded yet.");
                return;
            }
            for e in entries {
                let rule = e.rule.map_or("-", |r| r.code());
                println!(
                    "{} | {:<16} | {:<8?} | {:<2} | {}",
                    e.timestamp_utc.format("%H:%M:%S"),
                    e.command.as_str(),
                    e.outcome,
                    rule,
                    e.summary
                );
            }
        }
    }
}

