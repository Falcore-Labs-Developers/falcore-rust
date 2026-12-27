//! Client tools: let the agent act inside your editor. Register tools for a session, list them, and let the runner answer the agent's calls.
//!
//!     FALCORE_API_KEY=fal_test_... cargo run --example client_tools
use falcore::{Catalyst, Param, Tool};
use serde_json::json;

#[tokio::main]
async fn main() -> falcore::Result<()> {
    let catalyst = Catalyst::from_env()?; // creates a session for you
    println!("session: {}", catalyst.default_session());

    let place_clip = Tool::new("place_clip", "Place an audio file on the timeline")
        .param(Param::string("file_id").description("The file to place").required())
        .param(Param::number("start").description("Start time in seconds").required());
    let result = catalyst.tools().register(std::slice::from_ref(&place_clip)).send().await?;
    println!("registered: {:?} as {}", result.accepted, result.client_id);

    for tool in catalyst.tools().list().send().await? {
        println!("listed: {} - {}", tool.name, tool.description);
    }

    // The runner calls your function when the agent asks for the tool.
    let runner = catalyst.tool_runner("sdk").tool(
        "place_clip",
        "Place an audio file on the timeline",
        place_clip.to_definition()?["input_schema"].clone(),
        |call| {
            println!("agent asked for: {} {}", call.tool_name, call.arguments);
            Ok(json!({"track": 2, "offset": call.arguments["start"]}))
        },
    );
    let answer = runner
        .run(&catalyst.default_session(), Some("Put a whoosh at 2.5 seconds"), None, None, None)
        .await?;
    println!("agent says: {}", answer.reply().unwrap_or(""));

    catalyst.update_session_id("customer-42")?; // a new session: its tools are separate
    println!("tools in customer-42: {}", catalyst.tools().list().send().await?.len());
    Ok(())
}
