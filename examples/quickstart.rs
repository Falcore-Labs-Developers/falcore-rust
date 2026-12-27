//! cargo run --example quickstart   (needs FALCORE_API_KEY; a fal_test_ key costs nothing)
use falcore::Catalyst;

#[tokio::main]
async fn main() -> falcore::Result<()> {
    let catalyst = Catalyst::from_env()?;
    let sound = catalyst.wave().generate("rain on a tin roof").duration(4.0).send().await?;
    let path = catalyst.download(&sound).send().await?;
    println!("saved {} (request {})", path.display(), sound.request_id);

    let song = catalyst.composer().compose("calm piano").effort("low").send().await?;
    for (name, path) in catalyst.download_all(&song, "song").send().await? {
        println!("{name}: {}", path.display());
    }
    Ok(())
}
