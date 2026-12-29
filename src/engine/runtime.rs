// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Time and cancellation, without depending on an async runtime.

use std::future::{poll_fn, Future};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Waker};
use std::time::Duration;

/// Supplied by the product, from whichever runtime it uses.
pub trait Clock: Send + Sync {
    /// Time since any fixed point.
    fn now(&self) -> Duration;

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send;
}

/// The guarded data stays consistent if a holder panics.
pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Default)]
struct State {
    cancelled: bool,
    waiting: Vec<Waker>,
}

/// Clones share the signal. It cannot be reset.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<Mutex<State>>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        let waiting = {
            let mut state = locked(&self.0);
            state.cancelled = true;
            std::mem::take(&mut state.waiting)
        };
        waiting.into_iter().for_each(Waker::wake);
    }

    pub fn is_cancelled(&self) -> bool {
        locked(&self.0).cancelled
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Interrupt {
    Cancelled,
    TimedOut,
}

/// Runs `work` until it finishes, the deadline passes or `cancel` fires. Once
/// cancelled, `work` is not started.
pub(super) async fn bounded<T: Clock, F: Future>(
    clock: &T,
    cancel: &CancelToken,
    deadline: Duration,
    work: F,
) -> Result<F::Output, Interrupt> {
    let left = deadline.saturating_sub(clock.now());
    if left.is_zero() {
        return Err(Interrupt::TimedOut);
    }
    let mut work = pin!(work);
    let mut timer = pin!(clock.sleep(left));
    poll_fn(|cx| {
        {
            let mut state = locked(&cancel.0);
            if state.cancelled {
                return Poll::Ready(Err(Interrupt::Cancelled));
            }
            if !state.waiting.iter().any(|w| w.will_wake(cx.waker())) {
                state.waiting.push(cx.waker().clone());
            }
        }
        if let Poll::Ready(out) = work.as_mut().poll(cx) {
            return Poll::Ready(Ok(out));
        }
        timer.as_mut().poll(cx).map(|()| Err(Interrupt::TimedOut))
    })
    .await
}
