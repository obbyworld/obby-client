//! Logging in and looking after the account, as C sees it.

use std::ffi::c_char;

use obby_client::{Command, Event, LoginStep};

use crate::{ObbyClient, ObbyEvent, ObbyEventField, ObbyEventKind, str_from_ptr, submit};

/// Flatten an event about the account onto the C view of it.
///
/// `Event` is non-exhaustive, so a version of the engine newer than this ABI reaches a C caller as
/// an unknown kind with its JSON intact.
pub(crate) fn event_out(out: &mut ObbyEvent, event: &Event) {
    match event {
        Event::LoggedOut => out.kind = ObbyEventKind::LoggedOut,
        Event::LoginStep { step } => {
            out.kind = ObbyEventKind::LoginStep;
            match step {
                LoginStep::Totp => out.text(ObbyEventField::Step, "totp"),
                LoginStep::Passkey { challenge } => {
                    out.text(ObbyEventField::Step, "passkey");
                    out.text(ObbyEventField::Challenge, challenge);
                }
                _ => {}
            }
        }
        Event::StsPolicy { port, duration_s } => {
            out.kind = ObbyEventKind::StsPolicy;
            if let Some(port) = port {
                out.number(ObbyEventField::Port, u64::from(*port));
            }
            if let Some(duration_s) = duration_s {
                out.number(ObbyEventField::DurationS, *duration_s);
            }
        }
        Event::Account { update } => {
            out.kind = ObbyEventKind::Account;
            let update = serde_json::to_value(update).unwrap_or_default();
            out.member(ObbyEventField::Step, &update, "type");
            out.member(ObbyEventField::Account, &update, "account");
        }
        Event::TwoFactor { update } => {
            out.kind = ObbyEventKind::TwoFactor;
            let update = serde_json::to_value(update).unwrap_or_default();
            out.member(ObbyEventField::Step, &update, "type");
        }
        Event::PersistenceChanged { setting, active } => {
            out.kind = ObbyEventKind::PersistenceChanged;
            let setting = serde_json::to_value(setting).unwrap_or_default();
            out.text(ObbyEventField::Value, setting.as_str().unwrap_or_default());
            out.number(ObbyEventField::Active, u64::from(*active));
        }
        Event::BouncerNetworkChanged { network } => {
            out.kind = ObbyEventKind::BouncerNetworkChanged;
            out.text(ObbyEventField::Id, &network.id);
        }
        Event::BouncerNetworkRemoved { id } => {
            out.kind = ObbyEventKind::BouncerNetworkRemoved;
            out.text(ObbyEventField::Id, id);
        }
        Event::ServicesChanged { .. } => out.kind = ObbyEventKind::ServicesChanged,
        Event::PushRegistered { endpoint } => {
            out.kind = ObbyEventKind::PushRegistered;
            out.text(ObbyEventField::Endpoint, endpoint);
        }
        Event::PushUnregistered { endpoint } => {
            out.kind = ObbyEventKind::PushUnregistered;
            out.text(ObbyEventField::Endpoint, endpoint);
        }
        Event::RequestRefused { command, reason } => {
            out.kind = ObbyEventKind::RequestRefused;
            out.text(ObbyEventField::Command, command);
            out.text(ObbyEventField::Reason, &format!("{reason:?}"));
        }
        _ => {}
    }
}

/// Register an account. `account` is null for our nick, and `email` is null for a server that asks
/// for none.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_register(
    client: *mut ObbyClient,
    account: *const c_char,
    email: *const c_char,
    password: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::Register {
                account: str_from_ptr(account).map(ToOwned::to_owned),
                email: str_from_ptr(email).map(ToOwned::to_owned),
                password: str_from_ptr(password)?.into(),
            })
        })
    }
}

/// Give the server the code it sent for a new account.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_verify(
    client: *mut ObbyClient,
    account: *const c_char,
    code: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::Verify {
                account: str_from_ptr(account)?.to_owned(),
                code: str_from_ptr(code)?.into(),
            })
        })
    }
}

/// Ask the server to send a recovery code to the account's address.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_request_recovery(
    client: *mut ObbyClient,
    account: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::RequestRecovery {
                account: str_from_ptr(account)?.to_owned(),
            })
        })
    }
}

/// Give the server the recovery code, after which [`obby_client_set_password`] works.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_confirm_recovery(
    client: *mut ObbyClient,
    account: *const c_char,
    code: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::ConfirmRecovery {
                account: str_from_ptr(account)?.to_owned(),
                code: str_from_ptr(code)?.into(),
            })
        })
    }
}

/// Change the password of the account we are logged in to, or have just recovered.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_set_password(
    client: *mut ObbyClient,
    password: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::SetPassword {
                password: str_from_ptr(password)?.into(),
            })
        })
    }
}

/// Look at or change the account's second factors. `request_json` is one request in the shape
/// [`obby_client::TwoFactorRequest`] serialises to, such as `{"type":"list"}`.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_manage_two_factor(
    client: *mut ObbyClient,
    request_json: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::ManageTwoFactor {
                request: serde_json::from_str(str_from_ptr(request_json)?).ok()?,
            })
        })
    }
}

/// Choose whether the server keeps us online while no client is connected. `setting` is `on`, `off`
/// or `server_default`.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_set_persistence(
    client: *mut ObbyClient,
    setting: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::SetPersistence {
                setting: serde_json::from_value(str_from_ptr(setting)?.into()).ok()?,
            })
        })
    }
}

/// Look at or change the networks of a bouncer. `request_json` is one request in the shape
/// [`obby_client::BouncerRequest`] serialises to, such as `{"type":"list"}`.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_manage_bouncer(
    client: *mut ObbyClient,
    request_json: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::ManageBouncer {
                request: serde_json::from_str(str_from_ptr(request_json)?).ok()?,
            })
        })
    }
}

/// Ask the server to push to this address what we miss. `p256dh` and `auth` are the keys of the
/// subscription, in base64url.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_register_push(
    client: *mut ObbyClient,
    endpoint: *const c_char,
    p256dh: *const c_char,
    auth: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::RegisterPush {
                endpoint: str_from_ptr(endpoint)?.to_owned(),
                p256dh: str_from_ptr(p256dh)?.to_owned(),
                auth: str_from_ptr(auth)?.to_owned(),
            })
        })
    }
}

/// Ask the server to push nothing more to this address.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_unregister_push(
    client: *mut ObbyClient,
    endpoint: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::UnregisterPush {
                endpoint: str_from_ptr(endpoint)?.to_owned(),
            })
        })
    }
}

/// Answer what a login asked for. `answer_json` is one answer in the shape
/// [`obby_client::LoginAnswer`] serialises to, such as `{"type":"code","code":"123456"}`.
///
/// # Safety
/// As [`crate::obby_client_join`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obby_client_answer_login(
    client: *mut ObbyClient,
    answer_json: *const c_char,
) -> bool {
    unsafe {
        submit(client, || {
            Some(Command::AnswerLogin {
                answer: serde_json::from_str(str_from_ptr(answer_json)?).ok()?,
            })
        })
    }
}
