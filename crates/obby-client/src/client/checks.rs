//! What a command has to satisfy before any of it is sent.

use alloc::string::String;

use super::listings::is_mask_list;
use super::{BouncerRequest, TwoFactorRequest, account, bouncer};
use crate::command::{Command, HistoryPoint, HistoryRange};
#[cfg(feature = "obby")]
use crate::extensions::is_safe_service_url;
use crate::model::MAX_EMOJI_BYTES;
use crate::secret::Secret;

/// The longest name, address or setting we keep from a server.
pub(super) const MAX_VALUE: usize = 400;

/// True for text that fits in one parameter.
///
/// A space or a leading colon would move everything after it into another parameter, so the server
/// would act on something the host never named.
fn is_param(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(':')
        && !text.contains(|c: char| c == ' ' || c.is_control())
}

/// True for a nick, channel or message id. A comma would make it a list of them.
pub(super) fn is_name(name: &str) -> bool {
    is_param(name) && !name.contains(',')
}

fn is_mode_change(modes: &str) -> bool {
    !modes.is_empty()
        && modes
            .chars()
            .all(|c| c == '+' || c == '-' || c.is_ascii_alphabetic())
}

/// True for a channel name. `JOIN 0` leaves every channel, so `0` never is one.
fn is_channel_name(name: &str) -> bool {
    is_name(name) && name != "0"
}

fn all_names(names: &[String]) -> bool {
    names.iter().all(|name| is_name(name))
}

/// True for text that can end a line, such as a password with spaces in it.
fn is_text(text: &str) -> bool {
    !text.is_empty() && is_one_line(text)
}

fn is_one_line(text: &str) -> bool {
    !text.contains(['\r', '\n', '\0'])
}

fn is_secret_text(secret: &Secret) -> bool {
    is_text(secret.expose())
}

#[cfg(feature = "obby")]
fn is_push_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_=".contains(&byte))
}

fn is_range(range: &HistoryRange) -> bool {
    let is_place = |at: &HistoryPoint| at.msgid.as_deref().is_none_or(is_name);
    match range {
        HistoryRange::Latest => true,
        HistoryRange::Before { at } | HistoryRange::After { at } | HistoryRange::Around { at } => {
            is_place(at)
        }
        HistoryRange::Between { from, to } => is_place(from) && is_place(to),
    }
}

/// The name a command goes by in every binding.
pub(super) fn name(command: &Command) -> &'static str {
    match command {
        Command::Join { .. } => "join",
        Command::Part { .. } => "part",
        Command::Send { .. } => "send",
        Command::SetNick { .. } => "set_nick",
        Command::SetTopic { .. } => "set_topic",
        Command::SetAway { .. } => "set_away",
        Command::SetTyping { .. } => "set_typing",
        Command::AddReaction { .. } => "add_reaction",
        Command::RemoveReaction { .. } => "remove_reaction",
        Command::RedactMessage { .. } => "redact_message",
        Command::MarkRead { .. } => "mark_read",
        Command::History { .. } => "history",
        Command::Kick { .. } => "kick",
        Command::SetMode { .. } => "set_mode",
        Command::SetNamedMode { .. } => "set_named_mode",
        Command::RequestModes { .. } => "request_modes",
        Command::ListMasks { .. } => "list_masks",
        Command::ListChannels { .. } => "list_channels",
        Command::Invite { .. } => "invite",
        Command::SetRealname { .. } => "set_realname",
        Command::FetchMetadata { .. } => "fetch_metadata",
        Command::SetMetadata { .. } => "set_metadata",
        Command::SubscribeMetadata { .. } => "subscribe_metadata",
        Command::Whois { .. } => "whois",
        Command::RenameChannel { .. } => "rename_channel",
        Command::CreateInviteLink { .. } => "create_invite_link",
        Command::ListInviteLinks => "list_invite_links",
        Command::DeleteInviteLink { .. } => "delete_invite_link",
        Command::RedeemInviteCode { .. } => "redeem_invite_code",
        #[cfg(feature = "obby")]
        Command::RunBotCommand { .. } => "run_bot_command",
        #[cfg(feature = "obby")]
        Command::GenerateToken { .. } => "generate_token",
        #[cfg(feature = "obby")]
        Command::RegisterPush { .. } => "register_push",
        #[cfg(feature = "obby")]
        Command::UnregisterPush { .. } => "unregister_push",
        Command::WatchNicks { .. } => "watch_nicks",
        Command::UnwatchNicks { .. } => "unwatch_nicks",
        Command::ForgetConversation { .. } => "forget_conversation",
        Command::ReadPushed { .. } => "read_pushed",
        Command::SetHighlights { .. } => "set_highlights",
        Command::SetIgnored { .. } => "set_ignored",
        #[cfg(feature = "voice")]
        Command::SendVoiceSignal { .. } => "send_voice_signal",
        #[cfg(feature = "voice")]
        Command::RequestCallOffer { .. } => "request_call_offer",
        Command::AnswerLogin { .. } => "answer_login",
        Command::LogInAsOperator { .. } => "log_in_as_operator",
        #[cfg(feature = "obby")]
        Command::ManageBot { .. } => "manage_bot",
        Command::Register { .. } => "register",
        Command::Verify { .. } => "verify",
        Command::RequestRecovery { .. } => "request_recovery",
        Command::ConfirmRecovery { .. } => "confirm_recovery",
        Command::SetPassword { .. } => "set_password",
        Command::ManageTwoFactor { .. } => "manage_two_factor",
        Command::SetPersistence { .. } => "set_persistence",
        Command::ManageBouncer { .. } => "manage_bouncer",
        Command::Quit { .. } => "quit",
        #[cfg(feature = "e2ee")]
        Command::Encryption { .. } => "encryption",
        #[cfg(feature = "e2ee")]
        Command::ResetEncryptionIdentity => "reset_encryption_identity",
        Command::SendRawLine { .. } => "send_raw_line",
    }
}

/// The capabilities a command needs one of.
pub(super) fn needed_capabilities(command: &Command) -> &'static [&'static str] {
    match command {
        Command::RedactMessage { .. } => &["draft/message-redaction"],
        Command::SetMetadata { .. } | Command::FetchMetadata { .. } => &["draft/metadata-2"],
        Command::SetNamedMode { .. } => &["draft/named-modes"],
        Command::SetRealname { .. } => &["setname"],
        Command::RenameChannel { .. } => &["draft/channel-rename"],
        Command::CreateInviteLink { .. }
        | Command::ListInviteLinks
        | Command::DeleteInviteLink { .. }
        | Command::RedeemInviteCode { .. } => &["obby.world/invitation"],
        #[cfg(feature = "obby")]
        Command::GenerateToken { .. } => &["draft/authtoken"],
        #[cfg(feature = "obby")]
        Command::ManageBot { .. } => &["obby.world/channel-bots"],
        #[cfg(feature = "obby")]
        Command::RegisterPush { .. } | Command::UnregisterPush { .. } => {
            &["draft/webpush", "soju.im/webpush"]
        }
        Command::Register { .. } | Command::Verify { .. } => &[account::REGISTRATION],
        Command::RequestRecovery { .. }
        | Command::ConfirmRecovery { .. }
        | Command::SetPassword { .. } => &["draft/account-recovery"],
        Command::ManageTwoFactor { .. } => &["draft/account-2fa"],
        Command::SetPersistence { .. } => &["draft/persistence"],
        Command::ManageBouncer { .. } => &[bouncer::NETWORKS],
        _ => &[],
    }
}

/// The id a host gave a command that has one only when the host wants to hear how it ends.
pub(super) fn wanted_id(command: &Command) -> Option<u64> {
    match command {
        Command::SetTopic { id, .. }
        | Command::Kick { id, .. }
        | Command::SetMode { id, .. }
        | Command::SetNamedMode { id, .. }
        | Command::Invite { id, .. } => *id,
        #[cfg(feature = "obby")]
        Command::ManageBot { id, .. } => Some(*id),
        _ => None,
    }
}

/// True for a command that carries a secret, or that the server answers with one.
pub(super) fn is_secret(command: &Command) -> bool {
    match command {
        Command::LogInAsOperator { .. }
        | Command::Register { .. }
        | Command::Verify { .. }
        | Command::ConfirmRecovery { .. }
        | Command::SetPassword { .. } => true,
        #[cfg(feature = "obby")]
        Command::GenerateToken { .. } | Command::RegisterPush { .. } => true,
        Command::ManageTwoFactor { request } => !matches!(
            request,
            TwoFactorRequest::Status
                | TwoFactorRequest::List
                | TwoFactorRequest::Enable
                | TwoFactorRequest::Remove { .. }
        ),
        Command::ManageBouncer { request } => matches!(
            request,
            BouncerRequest::Add { .. } | BouncerRequest::Change { .. }
        ),
        _ => false,
    }
}

/// The argument of a command that no server could take as the host meant it.
pub(super) fn bad_argument(command: &Command) -> Option<&'static str> {
    let checks: &[(&'static str, bool)] = match command {
        Command::Join { channel, key } => &[
            ("channel", is_channel_name(channel)),
            ("key", key.as_ref().is_none_or(|key| is_name(key.expose()))),
        ],
        Command::Part { channel, .. } | Command::RequestModes { channel } => {
            &[("channel", is_channel_name(channel))]
        }
        #[cfg(feature = "voice")]
        Command::SendVoiceSignal { channel, .. } | Command::RequestCallOffer { channel } => {
            &[("channel", is_channel_name(channel))]
        }
        Command::SetTyping { target, .. } | Command::MarkRead { target, .. } => {
            &[("target", is_name(target))]
        }
        Command::Send {
            target, options, ..
        } => &[
            ("target", is_name(target)),
            ("reply_to", options.reply_to.as_deref().is_none_or(is_name)),
            (
                "context",
                options.context.as_deref().is_none_or(is_channel_name),
            ),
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
        Command::History { target, range, .. } => {
            &[("target", is_name(target)), ("range", is_range(range))]
        }
        Command::SetMetadata { target, key, .. } => &[
            ("target", target.as_deref().is_none_or(is_name)),
            ("key", is_name(key)),
        ],
        Command::FetchMetadata { targets } => &[("targets", all_names(targets))],
        Command::SetTopic { .. }
        | Command::Kick { .. }
        | Command::Invite { .. }
        | Command::RenameChannel { .. }
        | Command::SetMode { .. }
        | Command::SetNamedMode { .. }
        | Command::ListMasks { .. } => return bad_moderation_argument(command),
        Command::ListChannels { filters } => &[("filters", all_names(filters))],
        Command::SetRealname { realname } => &[("realname", is_text(realname))],
        Command::SubscribeMetadata { keys } => &[("keys", all_names(keys))],
        Command::SetNick { nick }
        | Command::Whois { nick }
        | Command::ForgetConversation { nick, .. } => &[("nick", is_name(nick))],
        Command::WatchNicks { nicks } | Command::UnwatchNicks { nicks } => {
            &[("nicks", all_names(nicks))]
        }
        Command::CreateInviteLink { channel, .. } => {
            &[("channel", channel.as_deref().is_none_or(is_channel_name))]
        }
        Command::DeleteInviteLink { share_id } => &[("share_id", is_name(share_id))],
        Command::RedeemInviteCode { code } => &[("code", is_name(code))],
        #[cfg(feature = "obby")]
        Command::RegisterPush { .. }
        | Command::UnregisterPush { .. }
        | Command::RunBotCommand { .. }
        | Command::ManageBot { .. }
        | Command::GenerateToken { .. } => return bad_service_argument(command),
        Command::LogInAsOperator { .. }
        | Command::Register { .. }
        | Command::Verify { .. }
        | Command::RequestRecovery { .. }
        | Command::ConfirmRecovery { .. }
        | Command::SetPassword { .. } => return bad_account_argument(command),
        Command::ManageTwoFactor { request } => return bad_two_factor_argument(request),
        Command::ManageBouncer { request } => return bad_bouncer_argument(request),
        #[cfg(feature = "e2ee")]
        Command::Encryption { nick, .. } => &[("nick", is_name(nick))],
        #[cfg(feature = "e2ee")]
        Command::ResetEncryptionIdentity => &[],
        Command::SetIgnored { masks } => &[("masks", all_names(masks))],
        Command::SetAway { .. }
        | Command::ReadPushed { .. }
        | Command::SetHighlights { .. }
        | Command::ListInviteLinks
        | Command::AnswerLogin { .. }
        | Command::SetPersistence { .. }
        | Command::Quit { .. }
        | Command::SendRawLine { .. } => &[],
    };
    first_bad(checks)
}

#[cfg(feature = "obby")]
fn bad_service_argument(command: &Command) -> Option<&'static str> {
    let checks: &[(&'static str, bool)] = match command {
        Command::RegisterPush {
            endpoint,
            p256dh,
            auth,
        } => &[
            ("endpoint", is_safe_service_url(endpoint)),
            ("p256dh", is_push_key(p256dh)),
            ("auth", is_push_key(auth.expose())),
        ],
        Command::UnregisterPush { endpoint } => &[("endpoint", is_safe_service_url(endpoint))],
        Command::GenerateToken { service } => &[("service", is_name(service))],
        Command::ManageBot { nick, .. } => &[("nick", is_name(nick))],
        Command::RunBotCommand { target, bot, .. } => &[
            ("target", is_name(target)),
            ("bot", bot.as_deref().is_none_or(is_name)),
        ],
        _ => &[],
    };
    first_bad(checks)
}

fn bad_moderation_argument(command: &Command) -> Option<&'static str> {
    let checks: &[(&'static str, bool)] = match command {
        // we write the lines of a topic as one
        Command::SetTopic { channel, topic, .. } => &[
            ("channel", is_channel_name(channel)),
            (
                "topic",
                topic.as_ref().is_none_or(|topic| !topic.contains('\0')),
            ),
        ],
        Command::Kick {
            channel,
            nick,
            reason,
            ..
        } => &[
            ("channel", is_channel_name(channel)),
            ("nick", is_name(nick)),
            ("reason", reason.as_deref().is_none_or(is_one_line)),
        ],
        Command::Invite { nick, channel, .. } => &[
            ("channel", is_channel_name(channel)),
            ("nick", is_name(nick)),
        ],
        Command::RenameChannel {
            channel, new_name, ..
        } => &[
            ("channel", is_channel_name(channel)),
            ("new_name", is_channel_name(new_name)),
        ],
        Command::SetMode {
            target,
            modes,
            args,
            ..
        } => &[
            ("target", is_name(target)),
            ("modes", is_mode_change(modes)),
            ("args", args.iter().all(|arg| is_param(arg))),
        ],
        Command::SetNamedMode {
            channel,
            name,
            value,
            ..
        } => &[
            ("channel", is_channel_name(channel)),
            ("name", is_param(name) && !name.contains('=')),
            ("value", value.as_deref().is_none_or(is_param)),
        ],
        Command::ListMasks { channel, mode } => &[
            ("channel", is_channel_name(channel)),
            ("mode", is_mask_list(*mode)),
        ],
        _ => &[],
    };
    first_bad(checks)
}

fn bad_account_argument(command: &Command) -> Option<&'static str> {
    let checks: &[(&'static str, bool)] = match command {
        Command::LogInAsOperator { name, password, .. } => &[
            ("name", is_name(name)),
            ("password", is_secret_text(password)),
        ],
        Command::Register { registration } => &[
            (
                "account",
                registration.account.as_deref().is_none_or(is_name),
            ),
            ("email", registration.email.as_deref().is_none_or(is_name)),
            ("password", is_secret_text(&registration.password)),
        ],
        Command::Verify { account, code } | Command::ConfirmRecovery { account, code } => &[
            ("account", is_name(account)),
            ("code", is_secret_text(code)),
        ],
        Command::RequestRecovery { account } => &[("account", is_name(account))],
        Command::SetPassword { password } => &[("password", is_secret_text(password))],
        _ => &[],
    };
    first_bad(checks)
}

fn bad_two_factor_argument(request: &TwoFactorRequest) -> Option<&'static str> {
    let checks: &[(&'static str, bool)] = match request {
        TwoFactorRequest::ConfirmTotp { name, code } => {
            &[("name", is_name(name)), ("code", is_secret_text(code))]
        }
        TwoFactorRequest::ConfirmPasskey { name, .. } => &[("name", is_name(name))],
        TwoFactorRequest::LinkProvider {
            provider,
            name,
            token,
        } => &[
            ("provider", is_name(provider)),
            ("name", is_name(name)),
            ("token", is_secret_text(token)),
        ],
        TwoFactorRequest::AddCertificate { name, fingerprint } => &[
            ("name", is_name(name)),
            ("fingerprint", is_name(fingerprint)),
        ],
        TwoFactorRequest::Remove { id } => &[("id", is_name(id))],
        TwoFactorRequest::Disable { proof, .. } => &[("proof", is_secret_text(proof))],
        TwoFactorRequest::Status
        | TwoFactorRequest::List
        | TwoFactorRequest::EnrolTotp
        | TwoFactorRequest::EnrolPasskey
        | TwoFactorRequest::Enable => &[],
    };
    first_bad(checks)
}

fn bad_bouncer_argument(request: &BouncerRequest) -> Option<&'static str> {
    let checks: &[(&'static str, bool)] = match request {
        BouncerRequest::List => &[],
        BouncerRequest::Add { attributes } => {
            &[("attributes", bouncer::are_attributes(attributes))]
        }
        BouncerRequest::Change { id, attributes } => &[
            ("id", is_name(id)),
            ("attributes", bouncer::are_attributes(attributes)),
        ],
        BouncerRequest::Delete { id } => &[("id", is_name(id))],
    };
    first_bad(checks)
}

fn first_bad(checks: &[(&'static str, bool)]) -> Option<&'static str> {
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
