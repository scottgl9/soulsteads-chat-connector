//! One temporary personal WeChat connection. Only answer the owner's /ping once.
use soulsteads_chat_connector::{
    Chat, Provider,
    access::{AccessPolicy, AccessRule, ContextScope, Interaction, SenderScope},
    commands::{CommandCatalog, CommandSpec},
    wechat_personal::{Pairing, Status},
};
use std::{
    io::IsTerminal,
    process::{Command, Stdio},
    time::Duration,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err("Use a private interactive terminal for pairing.".into());
    }
    tokio::time::timeout(Duration::from_secs(300), demo()).await?
}

async fn demo() -> Result<(), Box<dyn std::error::Error>> {
    let mut login = Pairing::begin().await?;
    println!(
        "Scan this QR in your own WeChat and confirm on your phone.\n{}",
        login.qr_terminal()
    );
    let mut pin = None;
    let bot = loop {
        match login.poll(pin.take().as_deref()).await? {
            Status::Waiting | Status::Scanned => tokio::time::sleep(Duration::from_secs(1)).await,
            Status::PinRequired => {
                let result = Command::new("systemd-ask-password")
                    .args(["--timeout=60", "Enter the WeChat confirmation digits"])
                    .stdin(Stdio::inherit())
                    .stderr(Stdio::inherit())
                    .output()?;
                if !result.status.success() {
                    return Err("PIN entry cancelled.".into());
                }
                pin = Some(String::from_utf8(result.stdout)?.trim().to_owned());
            }
            Status::Connected(bot) => break bot,
            Status::AlreadyBound => {
                return Err("Already bound. Use the saved account in your host.".into());
            }
            _ => return Err("Pairing stopped. Start a new attempt.".into()),
        }
    };
    println!("Send /ping in the paired ClawBot chat.");
    let grants = [AccessRule {
        provider: Provider::WeChatPersonal,
        conversation: bot.owner_id(),
        sender: SenderScope::Exact(bot.owner_id()),
        context: ContextScope::Main,
        interaction: Interaction::Command,
    }];
    let policy = AccessPolicy::new(&grants);
    let commands = CommandCatalog::new(&[CommandSpec {
        name: "ping",
        description: "Check this connection",
    }])?;
    let mut cursor = String::new();
    loop {
        let batch = bot.poll(&cursor).await?;
        for msg in batch.messages {
            if commands
                .admit_text(&msg, &policy, None)
                .is_some_and(|cmd| cmd.arguments.is_empty())
            {
                let _ = bot.indicate_typing(&msg).await;
                bot.respond_quoted(&msg, "pong").await?;
                println!("WeChat accepted the send. Check your phone for pong.");
                return Ok(());
            }
        }
        cursor = batch.next_cursor;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
