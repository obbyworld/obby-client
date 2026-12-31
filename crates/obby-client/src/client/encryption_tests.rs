//! Every command that can carry text to a person, held against the gate.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::Config;
use super::testing::{sent, welcomed};
use crate::command::{Command, SendKind, SendOptions, TypingState};
use crate::e2ee::{EncryptedFile, EncryptionAction, SavedKeys};
use crate::secret::Secret;

const SECRET: &str = "the text nobody else may read";

/// Whether the command says something to a person. A new command has to be judged here, and one
/// that does joins [`everything_said_to`].
fn speaks_to_a_person(command: &Command) -> bool {
    match command {
        Command::Send { .. }
        | Command::SetTyping { .. }
        | Command::RedactMessage { .. }
        | Command::SendRawLine { .. } => true,
        // a reaction stays readable, as the docs of the encryption state say
        Command::AddReaction { .. } | Command::RemoveReaction { .. } => false,
        Command::Join { .. }
        | Command::Part { .. }
        | Command::SetNick { .. }
        | Command::SetTopic { .. }
        | Command::SetAway { .. }
        | Command::MarkRead { .. }
        | Command::History { .. }
        | Command::Kick { .. }
        | Command::SetMode { .. }
        | Command::SetNamedMode { .. }
        | Command::RequestModes { .. }
        | Command::ListMasks { .. }
        | Command::ListChannels { .. }
        | Command::Invite { .. }
        | Command::SetRealname { .. }
        | Command::FetchMetadata { .. }
        | Command::SetMetadata { .. }
        | Command::SubscribeMetadata { .. }
        | Command::Whois { .. }
        | Command::RenameChannel { .. }
        | Command::CreateInviteLink { .. }
        | Command::ListInviteLinks
        | Command::DeleteInviteLink { .. }
        | Command::RedeemInviteCode { .. }
        | Command::WatchNicks { .. }
        | Command::UnwatchNicks { .. }
        | Command::ForgetConversation { .. }
        | Command::ReadPushed { .. }
        | Command::SetHighlights { .. }
        | Command::SetIgnored { .. }
        | Command::AnswerLogin { .. }
        | Command::LogInAsOperator { .. }
        | Command::Register { .. }
        | Command::Verify { .. }
        | Command::RequestRecovery { .. }
        | Command::ConfirmRecovery { .. }
        | Command::SetPassword { .. }
        | Command::ManageTwoFactor { .. }
        | Command::SetPersistence { .. }
        | Command::ManageBouncer { .. }
        | Command::Quit { .. }
        | Command::Encryption { .. }
        | Command::ResetEncryptionIdentity => false,
        #[cfg(feature = "obby")]
        Command::RunBotCommand { .. } => true,
        #[cfg(feature = "obby")]
        Command::GenerateToken { .. }
        | Command::ManageBot { .. }
        | Command::RegisterPush { .. }
        | Command::UnregisterPush { .. } => false,
        #[cfg(feature = "voice")]
        Command::SendVoiceSignal { .. } | Command::RequestCallOffer { .. } => false,
    }
}

fn everything_said_to(nick: &str) -> Vec<Command> {
    let (target, text) = (nick.to_string(), SECRET.to_string());
    let raw = |line: String| Command::SendRawLine { line: line.into() };
    let file = EncryptedFile {
        url: alloc::format!("https://files.example/{SECRET}"),
        key: Secret::from("a2V5"),
        nonce: "bm9uY2U=".to_string(),
        mime: "image/png".to_string(),
        name: text.clone(),
        size: 1,
    };
    let send = |kind, file| Command::Send {
        id: 1,
        target: target.clone(),
        text: alloc::format!("{SECRET}\n{SECRET}").into(),
        options: SendOptions {
            kind,
            reply_to: Some("m1".to_string()),
            tags: [("+note".to_string(), SECRET.replace(' ', "-"))].into(),
            file,
            ..SendOptions::default()
        },
    };
    alloc::vec![
        send(SendKind::Message, None),
        send(SendKind::Notice, None),
        send(SendKind::Action, None),
        send(SendKind::Message, Some(file)),
        Command::SetTyping {
            target: target.clone(),
            state: TypingState::Active,
        },
        Command::RedactMessage {
            target: target.clone(),
            msgid: "m1".to_string(),
            reason: Some(text),
        },
        raw(alloc::format!("PRIVMSG {nick} :{SECRET}")),
        raw(alloc::format!("NOTICE {nick} :{SECRET}")),
        raw(alloc::format!("CPRIVMSG {nick} #room :{SECRET}")),
        raw(alloc::format!("MEMO SEND {nick} :{SECRET}")),
        raw(alloc::format!("REDACT {nick} m1 :{SECRET}")),
        raw(alloc::format!("@+typing=active TAGMSG {nick}")),
        raw(alloc::format!("@+draft/bot-cmd=c2VjcmV0 TAGMSG {nick}")),
    ]
}

#[test]
fn every_command_that_speaks_to_a_person_passes_the_gate() {
    const CAPS: &str = "message-tags draft/message-redaction batch draft/multiline=max-bytes=4096";
    for keys in [SavedKeys::default(), SavedKeys::malformed()] {
        for command in everything_said_to("bob") {
            let mut client = welcomed(Config::new("alice"), CAPS);
            client.seed_random([1; 32]);
            client.load_keys(keys.clone());
            client.send(
                Command::Encryption {
                    nick: "bob".to_string(),
                    action: EncryptionAction::Start,
                },
                client.clock(),
            );
            sent(&mut client);
            let tried = alloc::format!("{command:?}");
            assert!(speaks_to_a_person(&command), "{tried}");
            client.send(command, client.clock());
            let sent = sent(&mut client);
            let is_harmless =
                |line: &str| line == "REDACT bob m1" || line.starts_with("PING obby-sent-");
            assert!(sent.lines().all(is_harmless), "{tried} sent {sent}");
        }
    }
}
