//! A background job: start it, do other work, wait for it.
use std::time::Duration;

#[tokio::main]
async fn main() -> falcore::Result<()> {
    let client = falcore::Falcore::new()?;
    let mut job = client
        .composer()
        .compose("music-demo", "warm lo-fi piano loop, 80 BPM")
        .duration(30.0)
        .start()
        .await?;
    println!("started {}", job.request_id);
    let env = job.wait_with(Duration::from_secs(900), |e| println!("  {:?}", e.status)).await?;
    client.files().download("music-demo", &env.files[0].file_id, "loop.wav", None).await?;
    Ok(())
}
