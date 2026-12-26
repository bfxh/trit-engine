//! Reject reply helpers for the plain server service.
//!
//! Split out of `server.rs` in round 107; same code, own module.

use super::*;

/// Build a `Reject` for an authority error, mirroring `trit-link`'s mapping.
pub(super) fn reject_for_error(
    error: &ServerError,
    client: ClientId,
    session: SessionToken,
) -> Reject {
    let code = error.reject_code();
    Reject {
        code,
        client,
        session,
        detail: code.message().to_owned(),
    }
}

/// Build the `BadSession` rejection used when a joined connection names a
/// client/session pair other than its own.
pub(super) fn reject_bad_session(client: ClientId, session: SessionToken) -> Reject {
    Reject {
        code: RejectCode::BadSession,
        client,
        session,
        detail: RejectCode::BadSession.message().to_owned(),
    }
}
