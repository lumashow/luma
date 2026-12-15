use std::time::Duration;

use rune::Tx;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Luma;

/// A burst — an orbit drag, a run of mode switches — is written once, after
/// it settles.
const SAVE_WAIT: Duration = Duration::from_millis(500);

pub struct Stored<T> {
    key: &'static str,
    account: bool,
    value: T,
    writes: u64,
}

impl<T: Default> Stored<T> {
    pub fn new(key: &'static str) -> Self {
        Self {
            key,
            account: false,
            value: T::default(),
            writes: 0,
        }
    }
}

impl<T> Stored<T> {
    /// Keep the item per account: it names things only that account can
    /// reach, such as its conversations.
    pub fn per_account(mut self) -> Self {
        self.account = true;
        self
    }
}

impl<T: Default + DeserializeOwned> Stored<T> {
    pub fn read(key: &'static str, stored: Option<&str>) -> Self {
        Self {
            key,
            account: false,
            value: stored
                .and_then(|json| serde_json::from_str(json).ok())
                .unwrap_or_default(),
            writes: 0,
        }
    }
}

impl<T> Stored<T> {
    pub fn value(&self) -> &T {
        &self.value
    }
}

impl Luma {
    pub fn account_key(&self, key: &str) -> String {
        format!("{key}:{}", self.library.user_id().unwrap_or_default())
    }

    pub fn store_session<T: Serialize + PartialEq + 'static>(
        &mut self,
        item: fn(&mut Luma) -> &mut Stored<T>,
        value: T,
    ) {
        let stored = item(self);
        if stored.value == value {
            return;
        }
        let Ok(json) = serde_json::to_string(&value) else {
            return;
        };
        stored.value = value;
        stored.writes += 1;
        let (name, account, generation) = (stored.key, stored.account, stored.writes);
        let key = if account {
            self.account_key(name)
        } else {
            name.to_owned()
        };
        self.unsaved_session.insert(key.clone(), json);
        self.after(SAVE_WAIT, move |luma: &mut Luma, _: &mut Tx| {
            if item(luma).writes != generation {
                return;
            }
            let Some(json) = luma.unsaved_session.remove(&key) else {
                return;
            };
            let write = luma.library.set_session_item(&key, &json);
            luma.spawn(write, |_, _, _| {});
        });
    }

    /// The way out of the app, for a quit and a restart into an update alike:
    /// every area finishes what it owes, the session is saved and usage data
    /// hears that the app did quit. Then `go` ends it.
    pub fn wind_down(&mut self, tx: &mut Tx, go: impl FnOnce(&mut Tx) + Send + 'static) {
        self.emit(crate::events::Event::Quitting, tx);
        let writes = self.flush_session();
        let usage = self.library.leave_usage();
        self.spawn(
            async move {
                for write in writes {
                    write.await;
                }
                usage.await;
            },
            |_, (), tx| go(tx),
        );
    }

    fn flush_session(&mut self) -> Vec<impl std::future::Future<Output = ()> + Send + use<>> {
        std::mem::take(&mut self.unsaved_session)
            .into_iter()
            .map(|(key, json)| {
                let write = self.library.set_session_item(&key, &json);
                async move {
                    let _ = write.await;
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_value_is_nothing_saved() {
        let read: Stored<Vec<u32>> = Stored::read("key", Some("not json"));
        assert!(read.value().is_empty());
        let read: Stored<Vec<u32>> = Stored::read("key", Some("[1,2]"));
        assert_eq!(read.value(), &vec![1, 2]);
    }
}
