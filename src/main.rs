//! The `falcore` CLI: a thin wrapper over the Rust SDK (`cargo install falcore`).

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use falcore::{mask_key, Approve, CatalystMcp, Decision, Error, Falcore, McpClient, ScoreOptions};
use futures_util::StreamExt;
use serde_json::{json, Value};
use uuid::Uuid;

const USAGE: &str = "\
falcore - sound effects, music and sound design for video

Usage:
  falcore [--version] [--base-url URL] [--json] <command> [args]

Commands:
  login                                save your API key (~/.config/falcore/config.json)
  usage                                balance and limits
  sound <prompt> [-o FILE] [-d SECS] [--session ID]
                                       generate a sound effect
  compose <prompt> [-o FILE] [-d SECS] [--effort low|mid] [--session ID]
                                       compose music
  chat <message> [--session ID]        talk to the agent (streams the reply)
  score <video> [-p PROMPT] [-o DIR] [-y|--yes] [--session ID]
                                       sound-design a video
  mcp config <client>                  print MCP setup (claude-code, claude-desktop, cursor, vscode, windsurf, stdio)
";

fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("FALCORE_CONFIG") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("falcore").join("config.json")
}

fn saved_key() -> Option<String> {
    let text = std::fs::read_to_string(config_path()).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    val.get("api_key").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from)
}

fn new_session(given: Option<String>) -> String {
    given.unwrap_or_else(|| format!("cli-{}", &Uuid::new_v4().simple().to_string()[..10]))
}

fn read_line_prompt(prompt: &str) -> io::Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

fn next_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    *i += 1;
    args.get(*i).cloned().ok_or_else(|| format!("missing value for {flag}"))
}

struct GlobalOpts {
    base_url: Option<String>,
    json: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    }

    let mut global = GlobalOpts { base_url: None, json: false };
    let mut i = 0usize;
    let cmd = loop {
        match raw.get(i).map(String::as_str) {
            Some("-h") | Some("--help") => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            Some("--version") | Some("-V") => {
                println!("falcore {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            Some("--json") => {
                global.json = true;
                i += 1;
            }
            Some("--base-url") => match next_value(&raw, &mut i, "--base-url") {
                Ok(v) => {
                    global.base_url = Some(v);
                    i += 1;
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    return ExitCode::from(2);
                }
            },
            Some(c) => {
                i += 1;
                break c.to_string();
            }
            None => {
                eprint!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    };
    let rest = &raw[i..];

    if cmd == "help" {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    if cmd == "mcp" {
        if rest.len() == 2 && rest[0] == "config" {
            match rest[1].parse::<McpClient>() {
                Ok(client) => {
                    println!("{}", CatalystMcp::config(client));
                    return ExitCode::SUCCESS;
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    return ExitCode::from(2);
                }
            }
        }
        eprintln!("Usage: falcore mcp config <claude-code|claude-desktop|cursor|vscode|windsurf|stdio>");
        return ExitCode::from(2);
    }

    if cmd == "login" {
        let key = match read_line_prompt("Falcore API key: ") {
            Ok(k) => k,
            Err(e) => {
                eprintln!("Error: {e}");
                return ExitCode::from(1);
            }
        };
        if !key.starts_with("fal_") {
            eprintln!("That does not look like a Falcore key (it starts with fal_live_ or fal_test_).");
            return ExitCode::from(2);
        }
        let path = config_path();
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                eprintln!("Error: {e}");
                return ExitCode::from(1);
            }
        }
        let body = serde_json::to_string(&json!({ "api_key": key })).unwrap_or_default();
        if let Err(e) = std::fs::write(&path, body) {
            eprintln!("Error: {e}");
            return ExitCode::from(1);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        println!("Saved {} to {}", mask_key(&key), path.display());
        return ExitCode::SUCCESS;
    }

    let api_key = std::env::var("FALCORE_API_KEY").ok().filter(|s| !s.is_empty()).or_else(saved_key);
    let mut builder = Falcore::builder().timeout(Duration::from_secs(600));
    if let Some(k) = api_key {
        builder = builder.api_key(k);
    }
    if let Some(u) = global.base_url {
        builder = builder.base_url(u);
    }
    let client = match builder.build() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error: {e}");
            return ExitCode::from(1);
        }
    };

    match dispatch(&cmd, rest, &client, global.json).await {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("Error: {e}");
            if let Error::Api(ref api) = e {
                if api.code.as_deref() == Some("QUOTA_EXCEEDED") {
                    eprintln!("You are out of plumes. Check `falcore usage`.");
                }
            }
            ExitCode::from(1)
        }
    }
}

async fn dispatch(cmd: &str, args: &[String], client: &Falcore, as_json: bool) -> Result<u8, Error> {
    match cmd {
        "usage" => {
            let u = client.usage().get().await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&u).unwrap_or_default());
            } else {
                let prefix = u.key.get("prefix").and_then(Value::as_str).unwrap_or("");
                let mode = u.key.get("mode").and_then(Value::as_str).unwrap_or("");
                println!(
                    "{} plumes left ({} used this month, {} requests); key {} ({})",
                    u.plumes.remaining, u.plumes.used, u.requests, prefix, mode
                );
                if u.plumes.exhausted {
                    println!("The balance has run out: new generation requests are refused until you add plumes.");
                }
            }
            Ok(0)
        }
        "sound" => {
            let mut prompt: Option<String> = None;
            let mut out = String::from("sound.wav");
            let mut duration: Option<f64> = None;
            let mut session: Option<String> = None;
            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "-o" | "--out" => out = next_value(args, &mut i, "--out").map_err(Error::InvalidParameter)?,
                    "-d" | "--duration" => {
                        let v = next_value(args, &mut i, "--duration").map_err(Error::InvalidParameter)?;
                        duration = Some(v.parse().map_err(|_| Error::InvalidParameter(format!("invalid duration: {v}")))?);
                    }
                    "--session" => session = Some(next_value(args, &mut i, "--session").map_err(Error::InvalidParameter)?),
                    other if other.starts_with('-') => return Err(Error::InvalidParameter(format!("unknown option: {other}"))),
                    other => prompt = Some(other.to_string()),
                }
                i += 1;
            }
            let prompt = prompt.ok_or_else(|| Error::InvalidParameter("missing prompt".into()))?;
            let sid = new_session(session);
            let mut req = client.wave().generate(&sid, &prompt);
            if let Some(d) = duration {
                req = req.duration(d);
            }
            let env = req.send().await?;
            let file_id = env
                .files
                .first()
                .map(|f| f.file_id.as_str())
                .ok_or_else(|| Error::Decode("response contained no files".into()))?;
            let path = client.files().download(&sid, file_id, &out, None).await?;
            if as_json {
                println!("{}", json!({ "file": path.display().to_string(), "request_id": env.request_id }));
            } else {
                println!("Saved {}", path.display());
            }
            Ok(0)
        }
        "compose" => {
            let mut prompt: Option<String> = None;
            let mut out = String::from("music.mp3");
            let mut duration: Option<f64> = None;
            let mut effort: Option<String> = None;
            let mut session: Option<String> = None;
            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "-o" | "--out" => out = next_value(args, &mut i, "--out").map_err(Error::InvalidParameter)?,
                    "-d" | "--duration" => {
                        let v = next_value(args, &mut i, "--duration").map_err(Error::InvalidParameter)?;
                        duration = Some(v.parse().map_err(|_| Error::InvalidParameter(format!("invalid duration: {v}")))?);
                    }
                    "--effort" => {
                        let v = next_value(args, &mut i, "--effort").map_err(Error::InvalidParameter)?;
                        if v != "low" && v != "mid" && v != "medium" {
                            return Err(Error::InvalidParameter(format!("invalid effort {v:?}; use low or mid")));
                        }
                        effort = Some(v);
                    }
                    "--session" => session = Some(next_value(args, &mut i, "--session").map_err(Error::InvalidParameter)?),
                    other if other.starts_with('-') => return Err(Error::InvalidParameter(format!("unknown option: {other}"))),
                    other => prompt = Some(other.to_string()),
                }
                i += 1;
            }
            let prompt = prompt.ok_or_else(|| Error::InvalidParameter("missing prompt".into()))?;
            let sid = new_session(session);
            let mut req = client.composer().compose(&sid, &prompt);
            if let Some(d) = duration {
                req = req.duration(d);
            }
            if let Some(e) = effort {
                req = req.effort(e);
            }
            let mut job = req.start().await?;
            let env = job.wait_with(Duration::from_secs(600), |e| eprintln!("  {:?}", e.status)).await?;
            let file_id = env
                .files
                .first()
                .map(|f| f.file_id.as_str())
                .ok_or_else(|| Error::Decode("response contained no files".into()))?;
            let path = client.files().download(&sid, file_id, &out, None).await?;
            if as_json {
                println!("{}", json!({ "file": path.display().to_string(), "request_id": env.request_id }));
            } else {
                println!("Saved {}", path.display());
            }
            Ok(0)
        }
        "chat" => {
            let mut message: Option<String> = None;
            let mut session = String::from("cli");
            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "--session" => session = next_value(args, &mut i, "--session").map_err(Error::InvalidParameter)?,
                    other if other.starts_with('-') => return Err(Error::InvalidParameter(format!("unknown option: {other}"))),
                    other => message = Some(other.to_string()),
                }
                i += 1;
            }
            let message = message.ok_or_else(|| Error::InvalidParameter("missing message".into()))?;
            let mut stream = client.chat().create(&session, &message).stream().await?;
            while let Some(frame) = stream.next().await {
                let frame = frame?;
                if frame.event == "message" {
                    if let Some(t) = frame.text() {
                        print!("{t}");
                        let _ = io::stdout().flush();
                    }
                }
            }
            println!();
            stream.get_final().await?;
            Ok(0)
        }
        "score" => {
            let mut video: Option<String> = None;
            let mut prompt = String::from("Add sound design: ambience, foley and effects.");
            let mut out = String::from("sounds");
            let mut yes = false;
            let mut session: Option<String> = None;
            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "-p" | "--prompt" => prompt = next_value(args, &mut i, "--prompt").map_err(Error::InvalidParameter)?,
                    "-o" | "--out" => out = next_value(args, &mut i, "--out").map_err(Error::InvalidParameter)?,
                    "-y" | "--yes" => yes = true,
                    "--session" => session = Some(next_value(args, &mut i, "--session").map_err(Error::InvalidParameter)?),
                    other if other.starts_with('-') => return Err(Error::InvalidParameter(format!("unknown option: {other}"))),
                    other => video = Some(other.to_string()),
                }
                i += 1;
            }
            let video = video.ok_or_else(|| Error::InvalidParameter("missing video path".into()))?;
            let approve = if yes {
                Approve::Auto
            } else {
                Approve::With(Arc::new(|plan: &str| {
                    let preview: String = plan.chars().take(2000).collect();
                    println!("{preview}{}", if plan.chars().count() > 2000 { "\n..." } else { "" });
                    match read_line_prompt("\nProceed with this plan? [y/N] ") {
                        Ok(ans) if matches!(ans.to_lowercase().as_str(), "y" | "yes") => Decision::Proceed,
                        _ => Decision::Decline,
                    }
                }))
            };
            let opts = ScoreOptions {
                prompt,
                session_id: session,
                approve,
                out_dir: Some(PathBuf::from(&out)),
                on_progress: Some(Arc::new(|m: &str| eprintln!("  {m}"))),
                ..ScoreOptions::default()
            };
            let result = client.sound_design().score_video(&video, opts).await?;
            if as_json {
                let files: Vec<String> = result.downloaded.iter().map(|p| p.display().to_string()).collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "session_id": result.session_id,
                        "approved": result.approved,
                        "files": files,
                    }))
                    .unwrap_or_default()
                );
            } else if result.approved {
                println!("{} layers saved to {out}/", result.downloaded.len());
            } else {
                println!("Plan not approved; nothing was generated.");
            }
            Ok(0)
        }
        other => {
            eprintln!("Unknown command: {other}\n\n{USAGE}");
            Ok(2)
        }
    }
}
