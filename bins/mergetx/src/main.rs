use clap::{Parser, Subcommand};
use mergetx_core::FileMergeOutcome;
use std::{fs, path::PathBuf, process::ExitCode};

mod mcp;

#[derive(Parser)]
#[command(version, about = "Conservative symbol-level Rust merge kernel")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}
#[derive(Subcommand)]
enum Commands {
    /// Durable local transactions. Cargo verification executes trusted repository code.
    Tx {
        #[arg(long, default_value = ".", global = true)]
        repo: PathBuf,
        #[command(subcommand)]
        action: TxCommand,
    },
    /// Read-only Rust CST analysis. Never runs repository code.
    Analyze {
        file: PathBuf,
        #[arg(long, default_value = "src/lib.rs")]
        path: String,
    },
    /// Symbol-level differences and public API changes.
    DiffSymbols {
        base: PathBuf,
        head: PathBuf,
        #[arg(long, default_value = "src/lib.rs")]
        path: String,
    },
    /// Three-way structured merge. JSON report on stdout; output written only on success.
    Merge {
        #[arg(long)]
        base: PathBuf,
        #[arg(long)]
        ours: PathBuf,
        #[arg(long)]
        theirs: PathBuf,
        #[arg(long, default_value = "src/lib.rs")]
        path: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Serve the durable transaction engine over MCP stdio JSON-RPC.
    Serve {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
}

#[derive(Subcommand)]
enum TxCommand {
    Begin {
        #[arg(long)]
        target_ref: String,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        request_id: String,
    },
    Lease {
        tx_id: String,
        #[arg(long, required = true)]
        symbols: Vec<String>,
    },
    CheckOverlap {
        #[arg(long, required = true)]
        symbols: Vec<String>,
    },
    Prepare {
        tx_id: String,
        #[arg(long)]
        head: String,
    },
    Commit {
        tx_id: String,
        #[arg(long)]
        commit_token: String,
        #[arg(long)]
        request_id: String,
    },
    Abort {
        tx_id: String,
        #[arg(long)]
        request_id: String,
    },
    Slice {
        tx_id: String,
    },
    Status {
        tx_id: String,
    },
    Reconcile,
}

async fn run() -> Result<u8, Box<dyn std::error::Error>> {
    match Cli::parse().command {
        Commands::Serve { repo } => {
            mcp::serve(repo).await?;
            Ok(0)
        }
        Commands::Tx { repo, action } => {
            let mut engine = mergetx_tx::Engine::open(&repo)?;
            let record = match action {
                TxCommand::Begin {
                    target_ref,
                    base,
                    request_id,
                } => engine.begin(&target_ref, base.as_deref(), &request_id)?,
                TxCommand::Lease { tx_id, symbols } => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&engine.lease(&tx_id, &symbols)?)?
                    );
                    return Ok(0);
                }
                TxCommand::CheckOverlap { symbols } => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&engine.overlap(&symbols)?)?
                    );
                    return Ok(0);
                }
                TxCommand::Prepare { tx_id, head } => engine.prepare(&tx_id, &head)?,
                TxCommand::Commit {
                    tx_id,
                    commit_token,
                    request_id,
                } => engine.commit(&tx_id, &commit_token, &request_id)?,
                TxCommand::Abort { tx_id, request_id } => engine.abort(&tx_id, &request_id)?,
                TxCommand::Status { tx_id } => engine.status(&tx_id)?,
                TxCommand::Slice { tx_id } => {
                    println!("{}", engine.slice(&tx_id)?);
                    return Ok(0);
                }
                TxCommand::Reconcile => {
                    println!("{}", serde_json::to_string_pretty(&engine.reconcile()?)?);
                    return Ok(0);
                }
            };
            let code = match record.state {
                mergetx_core::TxState::ConflictDetected | mergetx_core::TxState::Recomputing => 1,
                mergetx_core::TxState::FallbackNeeded => 2,
                mergetx_core::TxState::Failed | mergetx_core::TxState::Expired => 3,
                _ => 0,
            };
            println!("{}", serde_json::to_string_pretty(&record)?);
            Ok(code)
        }
        Commands::Analyze { file, path } => {
            let analysis = mergetx_lang_rust::analyze(&path, &fs::read_to_string(file)?)?;
            println!("{}", serde_json::to_string_pretty(&analysis)?);
            Ok(
                if analysis.syntax_valid && analysis.opaque_reasons.is_empty() {
                    0
                } else {
                    2
                },
            )
        }
        Commands::DiffSymbols { base, head, path } => {
            let base = mergetx_lang_rust::analyze(&path, &fs::read_to_string(base)?)?;
            let head = mergetx_lang_rust::analyze(&path, &fs::read_to_string(head)?)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&mergetx_lang_rust::diff_symbols(&base, &head))?
            );
            Ok(0)
        }
        Commands::Merge {
            base,
            ours,
            theirs,
            path,
            output,
        } => {
            let outcome = mergetx_merge::merge(
                &path,
                &fs::read_to_string(&base)?,
                &fs::read_to_string(&ours)?,
                &fs::read_to_string(&theirs)?,
            );
            if let FileMergeOutcome::Merged { source, .. } = &outcome
                && let Some(output) = output
            {
                if [&base, &ours, &theirs].into_iter().any(|p| {
                    p == &output
                        || fs::canonicalize(p)
                            .ok()
                            .zip(fs::canonicalize(&output).ok())
                            .is_some_and(|(a, b)| a == b)
                }) {
                    return Err("output must not overwrite a merge input".into());
                }
                fs::write(output, source)?;
            }
            println!("{}", serde_json::to_string_pretty(&outcome)?);
            Ok(match outcome {
                FileMergeOutcome::Merged { .. } => 0,
                FileMergeOutcome::Conflict { .. } => 1,
                FileMergeOutcome::OpaqueFallback { .. } => 2,
            })
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("mergetx: {error}");
            ExitCode::from(3)
        }
    }
}
