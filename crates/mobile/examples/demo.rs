//! The real service over isolated test data and a scripted provider, for trying it on a phone.
//! No personal chats are read and no provider runs. See docs/mobile-development.md.
//! `scripts/phone_demo.sh <dir>/mobile`
#[allow(dead_code)]
#[path = "../tests/support/mod.rs"]
mod support;

use smaller_talk_application::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::testing::Run;
use std::{fs::File, path::PathBuf, process::ExitCode, time::Duration};
use tokio::io::{AsyncBufReadExt, BufReader};
use uuid::Uuid;

const HELP: &str = "Commands:
  pair           show a pairing code
  NNNN           confirm the four digits on your phone and allow demo chat control
  update         rebuild and restart this demo when launched with scripts/phone_demo.sh
  control        allow chat control on previously paired demo phones
  readonly       withdraw chat control
  devices        list paired phones
  revoke         remove every paired phone
  off | on       stop or start listening
  quit
Words in a message you send from the phone choose the scripted reply:
  question, permission, link, plan (in Plan mode), slow, fail. Anything else gets a short answer.";

const REPLY: &str = "1. The function sorts the ranges, then walks them once.\n\n\
    ```rust\nif start <= *last_end { *last_end = (*last_end).max(end); }\n```\n\n\
    2. Ranges that touch are merged: café, naïve, 漢字, 😀.\n\n";

/// Play one turn. Sending fails once the turn is stopped, which ends the script.
async fn script(mut run: Run) -> Option<()> {
    let prompt = run.request.prompt.to_lowercase();
    let send = run.events.clone();
    let say = |text: &str| send.send(ExecutionEvent::TextDelta(text.into())).ok();
    send.send(ExecutionEvent::SteeringAvailable(true)).ok()?;
    let card = if prompt.contains("question") {
        Some(InteractionKind::Questions(vec![Question {
            id: "q".into(),
            prompt: "Which color should the button be?".into(),
            options: vec!["Green".into(), "Blue".into()],
            multiple: false,
            secret: false,
        }]))
    } else if prompt.contains("permission") {
        Some(InteractionKind::Approval(ApprovalPresentation {
            action: ApprovalAction::Command,
            fields: vec![ApprovalField {
                label: "Command".into(),
                value: "ls demo-project".into(),
                monospace: true,
            }],
            explanation: Some("Scripted request. Nothing is run.".into()),
            raw_arguments: String::new(),
            allow_label: "Allow".into(),
            linked_chat: None,
        }))
    } else if prompt.contains("link") {
        Some(InteractionKind::OpenLink(
            LinkRequest::new(
                "Demo".into(),
                "Open a browser step.".into(),
                "https://example.invalid/",
                None,
            )
            .ok()?,
        ))
    } else if prompt.contains("plan") && run.request.settings.plan_mode {
        Some(InteractionKind::LeavePlan {
            detail: "## Plan\n\n1. Read the files.\n2. Change one thing.".into(),
        })
    } else {
        None
    };
    if let Some(kind) = card {
        say("I need you before going on.\n\n")?;
        send.send(ExecutionEvent::Interaction(Interaction {
            id: Uuid::new_v4().to_string(),
            title: "Scripted request".into(),
            kind,
            deferred: false,
        }))
        .ok()?;
        let response = run.responses.recv().await?;
        let answer = match response.answers.values().next() {
            Some(values) => format!("You chose {}.", values.join(", ")),
            None if response.approved => "Approved. Continuing.".into(),
            None => "Declined. Nothing was done.".into(),
        };
        run.answer(&answer);
        return Some(());
    }
    if prompt.contains("fail") {
        say("Starting.")?;
        let _ = run.finish.send(Err("Scripted failure.".into()));
        return Some(());
    }
    send.send(ExecutionEvent::Activity(Activity::Responding))
        .ok()?;
    let steps = if prompt.contains("slow") { 300 } else { 20 };
    let mut steered = String::new();
    for step in 0..steps {
        say(&if step % 28 == 0 {
            format!("\n\n**Part {}.** {REPLY}", step / 28 + 1)
        } else {
            format!("word{step} ")
        })?;
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
            Some(command) = run.controls.recv() => {
                steered = format!(" I also took into account: {}.", command.input.prompt);
                send.send(ExecutionEvent::InputAccepted(command.input)).ok()?;
                let _ = command.result.send(SteerOutcome::Accepted);
            }
        }
    }
    run.answer(&format!("\n\nDone.{steered}"));
    Some(())
}

async fn seed(host: &support::Host, folder: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(&folder)?;
    let project = host
        .workspace
        .save_project(Project {
            id: Uuid::new_v4(),
            name: "Demo project".into(),
            folder: Some(folder),
        })
        .await?;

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
    host.workspace
        .save_preferences(
            live,
            ChatPreferences {
                project_id: Some(project.id.to_string()),
                ..Default::default()
            },
        )
        .await?;

    Ok(())
}

fn pairing(mobile: &smaller_talk_mobile::Mobile) {
    mobile.open_pairing();
    if let Some(code) = mobile.status().code {
        println!("Enter this code on your phone: {code}");
        println!("Then type the four digits shown on your phone here.");
    }
}

#[tokio::main]
async fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let setup =
        PathBuf::from(args.next().ok_or("pass the demo's mobile folder")?).canonicalize()?;
    let can_update = args.next().is_some_and(|arg| arg == "--with-updates");
    let data = setup.join("demo-data");
    std::fs::create_dir_all(&data)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data.join("demo.lock"))?;
    lock.try_lock()?;
    let new_data = !data.join("chats.sqlite3").exists();
    let mut host = support::host_with(Some(setup)).await;
    host.workspace.recover_interrupted_turns().await?;
    host.db.recover_queues().await?;
    // Keep the event channel drained, as the desktop would.
    let mut events = std::mem::replace(&mut host.events, tokio::sync::mpsc::unbounded_channel().1);
    tokio::spawn(async move { while events.recv().await.is_some() {} });
    if new_data {
        seed(&host, data.join("demo-project")).await?;
    }

    let mut runs = std::mem::replace(&mut host.runs, tokio::sync::mpsc::unbounded_channel().1);
    tokio::spawn(async move {
        while let Some(run) = runs.recv().await {
            tokio::spawn(script(run));
        }
    });

    println!("Open on your phone: {}", host.mobile.start().await?);
    if host.mobile.status().devices.is_empty() {
        pairing(&host.mobile);
    } else if can_update {
        println!("Already paired. Type update to load your latest changes, or help for commands.");
    }
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        match line.trim() {
            "pair" => pairing(&host.mobile),
            "update" if can_update => {
                host.mobile.stop().await;
                return Ok(ExitCode::from(75));
            }
            "update" => println!("Launch this demo with scripts/phone_demo.sh to enable updates."),
            "approve" => println!("Type the four digits shown on your phone."),
            command
                if command.starts_with("approve ")
                    || (command.len() == 4 && command.bytes().all(|b| b.is_ascii_digit())) =>
            {
                let number = command.strip_prefix("approve ").unwrap_or(command).trim();
                match host.mobile.approve_with_control(number) {
                    Ok(()) => println!("Phone approved with chat control."),
                    Err(_) => {
                        println!("No matching phone. Check the number or type pair for a new code.")
                    }
                }
            }
            command @ ("control" | "readonly") => {
                for device in host.mobile.status().devices {
                    host.mobile.set_control(device.id, command == "control")?;
                }
                println!(
                    "{} paired phone(s) updated.",
                    host.mobile.status().devices.len()
                );
            }
            "devices" => {
                for device in host.mobile.status().devices {
                    println!("{} control={}", device.id, device.control);
                }
            }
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
    host.mobile.stop().await;
    Ok(ExitCode::SUCCESS)
}
