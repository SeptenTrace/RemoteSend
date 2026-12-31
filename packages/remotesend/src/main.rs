//! CLI for scripts and interactive use. stdout is reserved for results.
use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use remotesend::{Config, Incoming, Node};
use serde_json::{Value, json};
use std::{io::Write, path::PathBuf, process::ExitCode, sync::Arc, time::Duration};
use tokio::time::{Instant, sleep};

#[derive(Parser)]
#[command(version, about = "Send original files to a paired RemoteSend device")]
struct Args {
    /// Dedicated identity and device database
    #[arg(long, env = "REMOTESEND_HOME", global = true)]
    home: Option<PathBuf>,
    /// Receiver directory (defaults to Downloads/RemoteSend)
    #[arg(long, env = "REMOTESEND_INBOX", global = true)]
    inbox: Option<PathBuf>,
    /// Local display name shared during pairing
    #[arg(
        long,
        env = "REMOTESEND_NAME",
        global = true,
        default_value = "RemoteSend CLI"
    )]
    name: String,
    /// auto: public Iroh discovery/relays, off: direct only, or a private HTTPS URL
    #[arg(long, env = "REMOTESEND_RELAY", global = true, default_value = "auto")]
    relay: String,
    /// Disable UDP paths to check actual relay connectivity
    #[arg(long, global = true)]
    relay_only: bool,
    /// Emit one JSON object per event, with a non-zero exit code on failure
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}
#[derive(Subcommand)]
enum Cmd {
    /// Print this profile's public device ID
    Identity,
    /// Show a one-use invitation and wait up to five minutes for pairing
    Invite {
        #[arg(long)]
        auto_accept: bool,
        /// Remain available for incoming files after pairing
        #[arg(long)]
        receive: bool,
        #[arg(long)]
        qr: bool,
    },
    /// Redeem a private invitation (omit it to read from stdin)
    Pair {
        ticket: Option<String>,
        #[arg(long = "as", default_value = "")]
        alias: String,
        #[arg(long)]
        auto_accept: bool,
    },
    /// Probe paired devices and print their online status
    Devices,
    /// Observe the selected path to a single paired peer without sending files
    Probe {
        #[arg(long)]
        to: String,
        /// Extra seconds to allow a relay connection to upgrade to direct UDP
        #[arg(long, default_value_t = 6, value_parser = clap::value_parser!(u64).range(1..=8))]
        wait: u64,
        /// Use only paired IPv6 addresses, with no relay, discovery or IPv4
        #[arg(long)]
        ipv6_only: bool,
    },
    /// Send one or more files and wait for verified receipts
    Send {
        #[arg(long)]
        to: String,
        /// Require a direct IPv6 path. Fail instead of falling back.
        #[arg(long)]
        ipv6_only: bool,
        /// Allow relay-assisted setup but require direct IP before starting new payload on each connection.
        #[arg(long)]
        require_direct_start: bool,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Listen until interrupted. Only devices with auto-accept can deliver unattended.
    Receive {
        #[arg(long)]
        once: bool,
    },
    /// Change whether this paired device can deliver without confirmation
    Trust {
        peer: String,
        #[arg(long,action=clap::ArgAction::Set)]
        auto_accept: bool,
    },
    /// Remove a paired public key and its receive permission
    Forget { peer: String },
}
fn emit(json_mode: bool, mut data: Value) {
    data["ok"] = json!(true);
    if json_mode {
        println!("{data}");
    } else if let Some(t) = data["ticket"].as_str() {
        println!("{t}");
    } else {
        println!("{}", serde_json::to_string_pretty(&data).unwrap());
    }
    let _ = std::io::stdout().flush();
}

async fn listen(node: &Arc<Node>, json_mode: bool, once: bool) -> Result<()> {
    let mut previous = Value::Null;
    loop {
        let status = node.status();
        for p in status["pending"].as_array().unwrap() {
            // Non-interactive listeners fail closed without holding up the sender.
            if let Some(id) = p["id"].as_str() {
                let _ = node.decide(id, false);
            }
        }
        let rows = &status["transfers"];
        if *rows != previous {
            emit(
                json_mode,
                json!({"event":"receive","transfers":rows,"inbox":status["inbox"],"id":status["id"]}),
            );
            previous = rows.clone();
            if once
                && rows
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["state"] == "complete" && r["batch_complete"] == true)
            {
                return Ok(());
            }
        }
        tokio::select! {
            result=tokio::signal::ctrl_c()=>{result?;return Ok(())},
            _=sleep(Duration::from_millis(500))=>{}
        }
    }
}

async fn run(args: &Args, node: &Arc<Node>) -> Result<()> {
    let j = args.json;
    let output = match &args.cmd {
        Cmd::Identity => json!({"id":node.id().to_string(),"name":node.config.name}),
        Cmd::Invite {
            auto_accept,
            receive,
            qr,
        } => {
            let result = node.invite(*auto_accept).await?;
            if *qr {
                let code = qrcode::QrCode::new(result["ticket"].as_str().unwrap())?;
                eprintln!(
                    "{}",
                    code.render::<qrcode::render::unicode::Dense1x2>()
                        .quiet_zone(true)
                        .build()
                );
            }
            emit(j, result);
            let start = Instant::now();
            while node.inviting() {
                tokio::select! {
                    r=tokio::signal::ctrl_c()=>{r?;bail!("invitation cancelled")},
                    _=sleep(Duration::from_millis(200))=>{}
                }
            }
            ensure!(
                start.elapsed() < Duration::from_secs(300),
                "invitation expired"
            );
            // Give the new peer time to receive its durable acknowledgement.
            sleep(Duration::from_millis(450)).await;
            let result = json!({"event":"paired","peers":node.status()["peers"]});
            if *receive {
                emit(j, result);
                return listen(node, j, false).await;
            }
            result
        }
        Cmd::Pair {
            ticket,
            alias,
            auto_accept,
        } => {
            let mut input = String::new();
            if ticket.is_none() {
                std::io::stdin().read_line(&mut input)?;
            }
            node.pair(ticket.as_deref().unwrap_or(&input), alias, *auto_accept)
                .await?
        }
        Cmd::Devices => {
            node.refresh().await;
            node.status()
        }
        Cmd::Probe { to, wait, .. } => node.probe(to, Duration::from_secs(*wait)).await?,
        Cmd::Send {
            to,
            files,
            require_direct_start,
            ..
        } => {
            let start = Instant::now();
            let mut result = node
                .send_with_policy(to, files, *require_direct_start)
                .await?;
            metrics(&mut result, start);
            result
        }
        Cmd::Receive { once } => return listen(node, j, *once).await,
        Cmd::Trust { peer, auto_accept } => {
            node.change(peer, Some(*auto_accept))?;
            json!({"peer":peer,"auto_accept":auto_accept})
        }
        Cmd::Forget { peer } => {
            node.change(peer, None)?;
            json!({"forgotten":peer})
        }
    };
    emit(j, output);
    Ok(())
}
fn metrics(result: &mut Value, start: Instant) {
    let bytes: u64 = result["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["size"].as_u64().unwrap() - f["resumed"].as_u64().unwrap())
        .sum();
    result["bytes_sent"] = json!(bytes);
    let written = result["payload_bytes_written"].as_u64().unwrap();
    result["bytes_per_second"] = json!((written as f64 / start.elapsed().as_secs_f64()) as u64);
}
async fn execute(args: &Args) -> Result<()> {
    let home = args
        .home
        .clone()
        .or_else(|| dirs::config_dir().map(|d| d.join("RemoteSend-CLI")))
        .context("specify --home")?;
    #[cfg(unix)]
    {
        use remotesend::local::{Request, call};
        let request = match &args.cmd {
            Cmd::Identity => Some(Request::Identity),
            Cmd::Devices if !args.relay_only => Some(Request::Devices),
            Cmd::Probe {
                to,
                wait,
                ipv6_only: false,
            } if !args.relay_only => Some(Request::Probe {
                to: to.clone(),
                wait: *wait,
            }),
            Cmd::Send {
                to,
                files,
                require_direct_start,
                ipv6_only: false,
            } if !args.relay_only => Some(Request::Send {
                to: to.clone(),
                files: files.clone(),
                require_direct_start: *require_direct_start,
            }),
            _ => None,
        };
        let start = Instant::now();
        if let Some(request) = request
            && let Some(mut result) =
                call(&std::path::absolute(&home)?, &args.relay, request).await?
        {
            if matches!(args.cmd, Cmd::Send { .. }) {
                metrics(&mut result, start);
            }
            emit(args.json, result);
            return Ok(());
        }
    }
    let inbox = args
        .inbox
        .clone()
        .or_else(|| dirs::download_dir().map(|d| d.join("RemoteSend")))
        .unwrap_or_else(|| home.join("Inbox"));
    let offline = matches!(
        args.cmd,
        Cmd::Identity | Cmd::Trust { .. } | Cmd::Forget { .. }
    );
    let config = Config {
        home: std::path::absolute(home)?,
        inbox: std::path::absolute(inbox)?,
        name: args.name.clone(),
        relay: Some(if offline {
            "off".into()
        } else {
            args.relay.clone()
        }),
        relay_only: !offline && args.relay_only,
    };
    let incoming = match args.cmd {
        Cmd::Receive { .. } | Cmd::Invite { receive: true, .. } => Incoming::Receive,
        Cmd::Invite { .. } => Incoming::PairingOnly,
        _ => Incoming::Disabled,
    };
    let node = if matches!(
        args.cmd,
        Cmd::Probe {
            ipv6_only: true,
            ..
        } | Cmd::Send {
            ipv6_only: true,
            ..
        }
    ) {
        Node::start_ipv6_sender(config).await?
    } else {
        Node::start_with_policy(config, false, incoming).await?
    };
    let outcome = run(args, &node).await;
    node.close().await;
    outcome
}
#[tokio::main(worker_threads = 3)]
async fn main() -> ExitCode {
    let args = match Args::try_parse() {
        Ok(a) => a,
        Err(e) if e.use_stderr() && std::env::args().any(|a| a == "--json") => {
            println!(
                "{}",
                json!({"ok":false,"error":"invalid arguments, see remotesend --help"})
            );
            return ExitCode::from(2);
        }
        Err(e) => e.exit(),
    };
    if let Err(error) = execute(&args).await {
        if args.json {
            let mut result = json!({"ok":false,"error":format!("{error:#}")});
            if error.is::<remotesend::DirectRequired>() {
                result["code"] = json!("direct_required");
            }
            println!("{result}");
        } else {
            eprintln!("RemoteSend: {error:#}");
        }
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
