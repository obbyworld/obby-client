//! What a command has to satisfy before any of it is sent.

use alloc::string::String;

use crate::command::Command;
use crate::model::MAX_EMOJI_BYTES;

/// True for a nick, channel or message id that fits in one parameter.
///
/// A space or a leading colon would move everything after it into another parameter, and a comma
/// would make it a list, so the server would act on something the host never named.
pub(super) fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(':')
        && !name.contains(|c: char| c == ' ' || c == ',' || c.is_control())
}

/// True for a channel name. `JOIN 0` leaves every channel, so `0` never is one.
fn is_channel_name(name: &str) -> bool {
    is_name(name) && name != "0"
}

fn all_names(names: &[String]) -> bool {
    names.iter().all(|name| is_name(name))
}

/// The name a command goes by in every binding.
pub(super) fn name(command: &Command) -> &'static str {
    match command {
        Command::Join { .. } => "join",
        Command::Part { .. } => "part",
        Command::SendMessage { .. } => "send_message",
        Command::SendNotice { .. } => "send_notice",
        Command::SendAction { .. } => "send_action",
        Command::Send { .. } => "send",
        Command::SetNick { .. } => "set_nick",
        Command::SetTopic { .. } => "set_topic",
        Command::SetAway { .. } => "set_away",
        Command::SetTyping { .. } => "set_typing",
        Command::AddReaction { .. } => "add_reaction",
        Command::RemoveReaction { .. } => "remove_reaction",
        Command::RedactMessage { .. } => "redact_message",
        Command::MarkRead { .. } => "mark_read",
        Command::FetchHistory { .. } => "fetch_history",
        Command::SetMetadata { .. } => "set_metadata",
        Command::SubscribeMetadata { .. } => "subscribe_metadata",
        Command::Whois { .. } => "whois",
        Command::RenameChannel { .. } => "rename_channel",
        Command::CreateInviteLink { .. } => "create_invite_link",
        Command::ListInviteLinks => "list_invite_links",
        Command::DeleteInviteLink { .. } => "delete_invite_link",
        Command::RedeemInviteCode { .. } => "redeem_invite_code",
        #[cfg(feature = "obby")]
        Command::GenerateToken { .. } => "generate_token",
        #[cfg(feature = "obby")]
        Command::RegisterPush { .. } => "register_push",
        #[cfg(feature = "obby")]
        Command::UnregisterPush { .. } => "unregister_push",
        Command::WatchNicks { .. } => "watch_nicks",
        Command::UnwatchNicks { .. } => "unwatch_nicks",
        #[cfg(feature = "voice")]
        Command::SendVoiceSignal { .. } => "send_voice_signal",
        #[cfg(feature = "voice")]
        Command::RequestCallOffer { .. } => "request_call_offer",
        Command::AnswerLogin { .. } => "answer_login",
        Command::Register { .. } => "register",
        Command::Verify { .. } => "verify",
        Command::RequestRecovery { .. } => "request_recovery",
        Command::ConfirmRecovery { .. } => "confirm_recovery",
        Command::SetPassword { .. } => "set_password",
        Command::ManageTwoFactor { .. } => "manage_two_factor",
        Command::SetPersistence { .. } => "set_persistence",
        Command::ManageBouncer { .. } => "manage_bouncer",
        Command::Quit { .. } => "quit",
        Command::SendRawLine { .. } => "send_raw_line",
    }
}

/// The capability a command needs, when it needs one.
pub(super) fn needed_capability(command: &Command) -> Option<&'static str> {
    match command {
        Command::SetTyping { .. }
        | Command::AddReaction { .. }
        | Command::RemoveReaction { .. } => Some("message-tags"),
        Command::RedactMessage { .. } => Some("draft/message-redaction"),
        Command::SetMetadata { .. } => Some("draft/metadata-2"),
        Command::RenameChannel { .. } => Some("draft/channel-rename"),
        Command::CreateInviteLink { .. }
        | Command::ListInviteLinks
        | Command::DeleteInviteLink { .. }
        | Command::RedeemInviteCode { .. } => Some("obby.world/invitation"),
        #[cfg(feature = "obby")]
        Command::GenerateToken { .. } => Some("draft/authtoken"),
        _ => None,
    }
}

/// The argument of a command that no server could take as the host meant it.
pub(super) fn bad_argument(command: &Command) -> Option<&'static str> {
    let checks: &[(&'static str, bool)] = match command {
        Command::Join { channel, key } => &[
            ("channel", is_channel_name(channel)),
            ("key", key.as_deref().is_none_or(is_name)),
        ],
        Command::Part { channel, .. } | Command::SetTopic { channel, .. } => {
            &[("channel", is_channel_name(channel))]
        }
        #[cfg(feature = "voice")]
        Command::SendVoiceSignal { channel, .. } | Command::RequestCallOffer { channel } => {
            &[("channel", is_channel_name(channel))]
        }
        Command::SendMessage { target, .. }
        | Command::SendNotice { target, .. }
        | Command::SendAction { target, .. }
        | Command::SetTyping { target, .. }
        | Command::MarkRead { target, .. } => &[("target", is_name(target))],
        Command::Send {
            target,
            reply_to,
            context,
            ..
        } => &[
            ("target", is_name(target)),
            ("reply_to", reply_to.as_deref().is_none_or(is_name)),
            ("context", context.as_deref().is_none_or(is_channel_name)),
        ],
        Command::AddReaction {
            target,
            msgid,
            emoji,
        }
        | Command::RemoveReaction {
            target,
            msgid,
            emoji,
        } => &[
            ("target", is_name(target)),
            ("msgid", is_name(msgid)),
            ("emoji", (1..=MAX_EMOJI_BYTES).contains(&emoji.len())),
        ],
        Command::RedactMessage { target, msgid, .. } => {
            &[("target", is_name(target)), ("msgid", is_name(msgid))]
        }
        Command::FetchHistory {
            target,
            before_msgid,
            ..
        } => &[
            ("target", is_name(target)),
            ("before_msgid", before_msgid.as_deref().is_none_or(is_name)),
        ],
        Command::SetMetadata { key, .. } => &[("key", is_name(key))],
        Command::SubscribeMetadata { keys } => &[("keys", all_names(keys))],
        Command::SetNick { nick } | Command::Whois { nick } => &[("nick", is_name(nick))],
        Command::WatchNicks { nicks } | Command::UnwatchNicks { nicks } => {
            &[("nicks", all_names(nicks))]
        }
        Command::RenameChannel {
            channel, new_name, ..
        } => &[
            ("channel", is_channel_name(channel)),
            ("new_name", is_channel_name(new_name)),
        ],
        Command::CreateInviteLink { channel, .. } => {
            &[("channel", channel.as_deref().is_none_or(is_channel_name))]
        }
        Command::DeleteInviteLink { share_id } => &[("share_id", is_name(share_id))],
        Command::RedeemInviteCode { code } => &[("code", is_name(code))],
        #[cfg(feature = "obby")]
        Command::RegisterPush { .. } | Command::UnregisterPush { .. } => &[],
        #[cfg(feature = "obby")]
        Command::GenerateToken { service } => &[("service", is_name(service))],
        Command::SetAway { .. }
        | Command::ListInviteLinks
        | Command::AnswerLogin { .. }
        | Command::Register { .. }
        | Command::Verify { .. }
        | Command::RequestRecovery { .. }
        | Command::ConfirmRecovery { .. }
        | Command::SetPassword { .. }
        | Command::ManageTwoFactor { .. }
        | Command::SetPersistence { .. }
        | Command::ManageBouncer { .. }
        | Command::Quit { .. }
        | Command::SendRawLine { .. } => &[],
    };
    checks
        .iter()
        .find(|(_, is_good)| !is_good)
        .map(|(argument, _)| *argument)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_one_parameter_and_one_target() {
        for name in ["#obby", "alice", "[a]`b", "abc-DEF_1/2+3=", "ünïcode"] {
            assert!(is_name(name), "{name}");
        }
        for name in [
            "", ":a", "a b", "a,b", "a\tb", "a\r", "a\nQUIT", "a\0", "a\u{7f}", "a\u{85}",
        ] {
            assert!(!is_name(name), "{name:?}");
        }
        assert!(!is_channel_name("0"));
    }
}
