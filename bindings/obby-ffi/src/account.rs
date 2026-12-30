//! Logging in and looking after the account, as C sees it.

use obby_client::{Event, LoginStep};

use crate::{ObbyEvent, ObbyEventField, ObbyEventKind};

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
                out.number(ObbyEventField::DurationS, u64::from(*duration_s));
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
        Event::PersistenceChanged {
            status: obby_client::PersistenceStatus { setting, active },
        } => {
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
        Event::ServicesChanged => out.kind = ObbyEventKind::ServicesChanged,
        Event::PushRegistered { endpoint } => {
            out.kind = ObbyEventKind::PushRegistered;
            out.text(ObbyEventField::Endpoint, endpoint);
        }
        Event::PushUnregistered { endpoint } => {
            out.kind = ObbyEventKind::PushUnregistered;
            out.text(ObbyEventField::Endpoint, endpoint);
        }
        _ => {}
    }
}
