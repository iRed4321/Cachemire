//! One guard for work whose answer may come too late: a [`Latest`] hands out [`Ticket`]s,
//! and only the last one handed out is still wanted. Taking a new ticket cancels the
//! work run under the ones before ([`Ticket::run`]) and makes their answers stale.

use std::future::Future;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

/// Hands out [`Ticket`]s, the last one being the only one still wanted. Clones share it.
#[derive(Clone, Default)]
pub struct Latest(Arc<Mutex<CancellationToken>>);

impl Latest {
    /// A ticket for new work: every ticket handed out before stops being the latest.
    pub fn next(&self) -> Ticket {
        self.replace(CancellationToken::new())
    }

    /// [`Latest::next`] for work that also stops with `parent`'s (a walk of a connection left).
    pub fn next_within(&self, parent: &Ticket) -> Ticket {
        self.replace(parent.0.child_token())
    }

    /// The latest ticket, superseding none: work that only ends with the next [`Latest::next`].
    pub fn current(&self) -> Ticket {
        Ticket(self.0.lock().clone())
    }

    /// No work is wanted any more: every ticket handed out stops being the latest.
    pub fn stop(&self) {
        self.next();
    }

    fn replace(&self, token: CancellationToken) -> Ticket {
        let mut current = self.0.lock();
        current.cancel();
        *current = token;
        Ticket(current.clone())
    }
}

/// A piece of work's claim, still wanted until a newer ticket is taken from its [`Latest`].
#[derive(Clone)]
pub struct Ticket(CancellationToken);

impl Ticket {
    /// Whether no newer ticket was taken since: its answer may still be shown.
    pub fn is_latest(&self) -> bool {
        !self.0.is_cancelled()
    }

    /// Runs `work` to its end (`Some`), or stops it once the ticket is superseded (`None`).
    pub async fn run<F: Future>(self, work: F) -> Option<F::Output> {
        self.0.run_until_cancelled_owned(work).await
    }
}
