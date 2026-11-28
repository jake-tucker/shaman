//! The open Session as it lands: the projection a Client keeps of one
//! Session's stream.

use shaman_protocol::{
    SessionId, SessionSnapshot, SessionUpdate, session_projection::apply_update,
};

#[cfg(test)]
mod tests;

/// Client-side projection of one provider-neutral Session stream.
#[derive(Clone, Debug)]
pub struct SessionProjection {
    snapshot: SessionSnapshot,
}

/// Why an update from a Session's stream could not land on the projection
/// held of it, in words a reader may be shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateRefused(String);

impl std::fmt::Display for UpdateRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for UpdateRefused {}

impl SessionProjection {
    pub fn new(snapshot: SessionSnapshot) -> Self {
        Self { snapshot }
    }

    pub fn snapshot(&self) -> &SessionSnapshot {
        &self.snapshot
    }

    pub fn session_id(&self) -> SessionId {
        self.snapshot.session.id
    }

    /// Applies the next update from the Session's stream. A snapshot read
    /// out of band, such as the one a submission reconciles against, may land
    /// ahead of the stream; the updates it already covers are passed over
    /// until the stream catches up to it. Answers whether the update landed.
    pub fn apply(&mut self, update: SessionUpdate) -> Result<bool, UpdateRefused> {
        if update.session_id != self.session_id() {
            return Err(UpdateRefused(
                "Session update targeted a different Session".to_owned(),
            ));
        }
        if update.revision <= self.snapshot.revision {
            return Ok(false);
        }
        apply_update(&mut self.snapshot, &update)
            .map_err(|error| UpdateRefused(format!("{error:#}")))?;
        Ok(true)
    }
}
