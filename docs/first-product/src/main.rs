// Soundscape Studio: turn a scene description into a small sound kit (three ambience layers and a music bed).
//   cargo run -- "rainy night street" --mood calm --out kit
use std::path::PathBuf;
use std::time::Duration;

use falcore::{Catalyst, Error, ErrorKind};
use serde_json::json;

struct Options {
    scene: String,
    mood: String,
    out: PathBuf,
    music_seconds: f64,
    background: bool,
}

fn ambience_prompts(scene: &str, mood: &str) -> Vec<String> {
    // Three layers that sit together: a bed, close detail and distant depth.
    vec![
        format!("{scene}, steady ambient bed, {mood} mood"),
        format!("{scene}, close detail sounds, {mood} mood"),
        format!("{scene}, distant background layers, {mood} mood"),
    ]
}

async fn build_kit(catalyst: &Catalyst, o: &Options) -> falcore::Result<()> {
    std::fs::create_dir_all(&o.out)?;
    let mut spent = 0;

    // 1. Check the balance first (free, and works at a zero balance).
    let balance = catalyst.usage().get().await?.plumes.remaining;
    println!("Balance: {balance} plumes");
    if balance <= 0 {
        return Err(Error::Config("No plumes left. Ask your administrator to top up, or use a fal_test_ key.".into()));
    }

    // 2. Three ambience layers in one call.
    let prompts = ambience_prompts(&o.scene, &o.mood);
    println!("Generating {} ambience layers...", prompts.len());
    let sounds = catalyst.wave().generate_many(prompts.clone()).duration(8.0).send().await?;
    spent += sounds.usage.plumes;
    let mut files = Vec::new();
    for (i, (prompt, f)) in prompts.iter().zip(&sounds.files).enumerate() {
        let name = format!("ambience-{}.mp3", i + 1);
        let path = catalyst.download(f).to(o.out.join(&name)).send().await?;
        files.push(json!({"name": name, "role": "ambience", "prompt": prompt, "file_id": f.file_id}));
        println!("  saved {}", path.display());
    }

    // 3. A music bed. Short tracks can be waited for; long ones run in the background.
    let music_prompt = format!("{} underscore for: {}", o.mood, o.scene);
    println!("Composing {}s of music{}...", o.music_seconds, if o.background { " in the background" } else { "" });
    let master = if o.background {
        let mut job = catalyst.composer().compose(&music_prompt).effort("low").duration(o.music_seconds).start().await?;
        let env = job.wait_with(Duration::from_secs(600), |e| println!("  music is {}", format!("{:?}", e.status).to_lowercase())).await?;
        spent += env.usage.plumes;
        env.files.iter().find(|f| f.role.as_deref() == Some("master")).cloned().expect("a composition always has a master")
    } else {
        let song = catalyst.composer().compose(&music_prompt).effort("low").duration(o.music_seconds).send().await?;
        spent += song.usage.plumes;
        song.master().cloned().expect("a composition always has a master")
    };
    let path = catalyst.download(&master).to(o.out.join("music.mp3")).send().await?;
    files.push(json!({"name": "music.mp3", "role": "music", "prompt": music_prompt, "file_id": master.file_id}));
    println!("  saved {}", path.display());

    // 4. Write down what was made.
    let manifest = json!({"scene": o.scene, "mood": o.mood, "session_id": catalyst.default_session(), "plumes_spent": spent, "files": files});
    std::fs::write(o.out.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap())?;
    println!("Done. {spent} plumes spent. Manifest: {}", o.out.join("manifest.json").display());
    Ok(())
}

fn parse_args() -> Options {
    let mut o = Options { scene: String::new(), mood: "calm".into(), out: "kit".into(), music_seconds: 30.0, background: false };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--mood" => o.mood = args.next().unwrap_or(o.mood),
            "--out" => o.out = args.next().map(PathBuf::from).unwrap_or(o.out),
            "--music-seconds" => o.music_seconds = args.next().and_then(|v| v.parse().ok()).unwrap_or(o.music_seconds),
            "--background" => o.background = true,
            s if !s.starts_with("--") => o.scene = s.to_string(),
            _ => {}
        }
    }
    if o.scene.is_empty() {
        eprintln!("Usage: soundscape \"rainy night street\" [--mood calm] [--out kit] [--music-seconds 30] [--background]");
        std::process::exit(2);
    }
    o
}

#[tokio::main]
async fn main() {
    let options = parse_args();
    let catalyst = match Catalyst::from_env() {
        // reads FALCORE_API_KEY (and FALCORE_BASE_URL when you point it at the mock)
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = build_kit(&catalyst, &options).await {
        match e.api() {
            Some(a) if a.kind == ErrorKind::InvalidRequest => eprintln!("Check your input: {}", a.message),
            Some(a) if a.kind == ErrorKind::Authentication => eprintln!("Your key was refused ({}). Check FALCORE_API_KEY.", a.code.as_deref().unwrap_or("no code")),
            Some(a) if a.kind == ErrorKind::QuotaExceeded => eprintln!("Out of plumes: {}. Nothing was charged for the failed call.", a.details.as_ref().map(|d| d.to_string()).unwrap_or_default()),
            Some(a) if a.kind == ErrorKind::RateLimit => eprintln!("Slow down: try again in {} seconds.", a.retry_after.map_or("a few".to_string(), |d| d.as_secs().to_string())),
            Some(a) => eprintln!("The API said {:?} {:?}. Quote request {:?} to support.", a.status, a.code, a.request_id),
            None if matches!(e, Error::Connection(_) | Error::Timeout) => eprintln!("Could not reach the API. Check your network and try again."),
            None => eprintln!("{e}"),
        }
        std::process::exit(1);
    }
}
