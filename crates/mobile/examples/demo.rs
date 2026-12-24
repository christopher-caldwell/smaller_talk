//! The real service over throwaway data and a scripted provider, for trying it on a phone.
//! No personal chats are read. Run `scripts/mobile_setup.py --data-dir <dir>` first, then
//! `cargo run -p smaller-talk-mobile --example demo -- <dir>/mobile`.
#[allow(dead_code)]
#[path = "../tests/support/mod.rs"]
mod support;

use smaller_talk_application::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::testing::Run;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use uuid::Uuid;

const HELP: &str = "Commands:
  pair      show a pairing code
  approve NNNN   enter the four digits shown on your phone to approve it
  stream    stream a reply for about 30 seconds
  ask       start a turn that asks a question
  answer    answer that question
  devices   list paired phones
  revoke    remove every paired phone
  off | on  stop or start listening
  quit";

const REPLY: &str = "1. The function sorts the ranges, then walks them once.\n\n\
    ```rust\nif start <= *last_end { *last_end = (*last_end).max(end); }\n```\n\n\
    2. Ranges that touch are merged: café, naïve, 漢字, 😀.\n\n";

async fn stream(run: Run) {
    for step in 0..280 {
        let piece: String = if step % 28 == 0 {
            format!("\n\n**Part {}.** {REPLY}", step / 28 + 1)
        } else {
            format!("word{step} ")
        };
        if run.events.send(ExecutionEvent::TextDelta(piece)).is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    run.answer("\n\nDone.");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let setup = std::env::args()
        .nth(1)
        .ok_or("pass the mobile folder made by scripts/mobile_setup.py")?;
    let mut host = support::host_with(Some(setup.into())).await;
    // Keep the event channel drained, as the desktop would.
    let mut events = std::mem::replace(&mut host.events, tokio::sync::mpsc::unbounded_channel().1);
    tokio::spawn(async move { while events.recv().await.is_some() {} });

    let long = host.chat().await;
    host.chats
        .rename_chat(long, "Synthetic long history".into())
        .await?;
    for n in 0..80 {
        host.db
            .append_message(NewMessage {
                id: Uuid::new_v4(),
                chat_id: long,
                role: if n % 2 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                body: format!("Synthetic message {n}. {REPLY}"),
                created_at: chrono::Utc::now() - chrono::Duration::seconds(80 - n),
            })
            .await?;
    }
    let live = host.chat().await;
    host.chats
        .rename_chat(live, "Synthetic live chat".into())
        .await?;
    let asking = host.chat().await;
    host.chats
        .rename_chat(asking, "Synthetic question".into())
        .await?;

    println!("{}\n{HELP}", host.mobile.start().await?);
    let mut waiting: Option<Run> = None;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        match line.trim() {
            "pair" => {
                host.mobile.open_pairing();
                println!("Code: {}", host.mobile.status().code.unwrap_or_default());
            }
            "approve" => println!("Type approve followed by the four digits on your phone."),
            command if command.starts_with("approve ") => {
                let number = command["approve ".len()..].trim();
                match host.mobile.approve(number) {
                    Ok(()) => println!("Approved."),
                    Err(_) => {
                        println!("No matching phone. Check the number or start pairing again.")
                    }
                }
            }
            "stream" => {
                let run = host.send(live, "Explain merge_ranges").await;
                tokio::spawn(stream(run));
            }
            "ask" => {
                let run = host.send(asking, "Ask me something").await;
                run.events.send(ExecutionEvent::TextDelta(
                    "I need one detail before going on.".into(),
                ))?;
                run.events.send(ExecutionEvent::Interaction(Interaction {
                    id: "demo".into(),
                    title: "A question".into(),
                    kind: InteractionKind::Questions(vec![Question {
                        id: "q".into(),
                        prompt: "Which color should the button be?".into(),
                        options: vec!["Green".into(), "Blue".into()],
                        multiple: false,
                        secret: false,
                    }]),
                    deferred: false,
                }))?;
                waiting = Some(run);
            }
            "answer" => match waiting.take() {
                Some(run) => {
                    host.queue.respond(RespondQueueInput {
                        chat_id: asking,
                        response: InteractionResponse {
                            id: "demo".into(),
                            approved: true,
                            ..Default::default()
                        },
                    });
                    run.answer("\n\nThank you. The button is green.");
                }
                None => println!("Nothing is waiting."),
            },
            "devices" => println!("{} paired", host.mobile.status().devices.len()),
            "revoke" => {
                for device in host.mobile.status().devices {
                    host.mobile.revoke(device.id)?;
                }
                println!("Removed.");
            }
            "off" => {
                host.mobile.stop().await;
                println!("Not listening.");
            }
            "on" => println!("{}", host.mobile.start().await?),
            "quit" => break,
            _ => println!("{HELP}"),
        }
    }
    Ok(())
}
