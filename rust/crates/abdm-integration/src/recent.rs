//! Recognising a request that arrives twice.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// How many requests are remembered.
const KEEP: usize = 256;
const MAX_ID_LENGTH: usize = 128;

/// The last requests, by their `requestId`.
///
/// The extension gives each click an id. When one way into the app fails or takes too long
/// (HTTP, native messaging, an `abdm://` link), it sends the same request with the same id
/// over the next one. Such repeats are ignored.
#[derive(Debug, Default)]
pub struct RecentRequests {
    ids: Mutex<VecDeque<String>>,
}

impl RecentRequests {
    /// Remember a request. `false` if it was here before: a repeat, to be ignored. A request
    /// without a usable id is always new.
    pub fn first_time(&self, request_id: Option<&str>) -> bool {
        let Some(id) = usable(request_id) else { return true };
        let mut ids = self.ids();
        if ids.iter().any(|known| known == id) {
            return false;
        }
        ids.push_back(id.to_owned());
        if ids.len() > KEEP {
            ids.pop_front();
        }
        true
    }

    /// Forget a request that failed, so that the next try is not taken for a repeat.
    pub fn forget(&self, request_id: Option<&str>) {
        if let Some(id) = usable(request_id) {
            self.ids().retain(|known| known != id);
        }
    }

    fn ids(&self) -> MutexGuard<'_, VecDeque<String>> {
        self.ids.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn usable(request_id: Option<&str>) -> Option<&str> {
    request_id.filter(|id| !id.is_empty() && id.len() <= MAX_ID_LENGTH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_without_a_usable_id_are_always_new() {
        let recent = RecentRequests::default();
        let long = "x".repeat(MAX_ID_LENGTH + 1);
        for id in [None, Some(""), Some(long.as_str())] {
            assert!(recent.first_time(id) && recent.first_time(id), "{id:?}");
        }
    }

    #[test]
    fn only_the_last_requests_are_remembered() {
        let recent = RecentRequests::default();
        for number in 0..=KEEP {
            assert!(recent.first_time(Some(&format!("id-{number}"))));
        }
        let last = format!("id-{KEEP}");
        assert!(!recent.first_time(Some(&last)));
        assert!(recent.first_time(Some("id-0")), "the oldest ids are dropped");
        recent.forget(Some(&last));
        assert!(recent.first_time(Some(&last)));
    }
}
