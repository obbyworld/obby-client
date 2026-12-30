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
        _ => {}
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
