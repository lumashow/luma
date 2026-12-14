use std::future::Future;
use std::time::Duration;

use rune::Tx;

use crate::Luma;

impl Luma {
    /// `work` is usually a `Library` call, made before this
    /// so it holds no borrow of `self`.
    pub fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
        then: impl FnOnce(&mut Luma, T, &mut Tx) + Send + 'static,
    ) {
        self.spawn_if(work, move |luma, value, tx| {
            then(luma, value, tx);
            true
        });
    }

    pub fn spawn_if<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
        then: impl FnOnce(&mut Luma, T, &mut Tx) -> bool + Send + 'static,
    ) {
        let app = self.handle().clone();
        self.library.tokio().spawn(async move {
            let value = work.await;
            app.update_if(move |luma, tx| then(luma, value, tx));
        });
    }

    /// On the library's runtime rather than Rune's virtual clock so a headless
    /// run and a window wait the same real time for the backend.
    pub fn after(&self, wait: Duration, then: impl FnOnce(&mut Luma, &mut Tx) + Send + 'static) {
        let app = self.handle().clone();
        self.library.tokio().spawn(async move {
            tokio::time::sleep(wait).await;
            app.update(then);
        });
    }

    /// [`Luma::after`] for a wait whose end might change nothing on screen: a
    /// re-poll that only starts the next read would otherwise redraw the
    /// window every time it fires.
    pub fn after_if(
        &self,
        wait: Duration,
        then: impl FnOnce(&mut Luma, &mut Tx) -> bool + Send + 'static,
    ) {
        let app = self.handle().clone();
        self.library.tokio().spawn(async move {
            tokio::time::sleep(wait).await;
            app.update_if(then);
        });
    }

    /// A lagged receiver skips to the newest message.
    pub fn watch<T: Clone + Send + 'static>(
        &self,
        mut stream: tokio::sync::broadcast::Receiver<T>,
        each: fn(&mut Luma, T, &mut Tx),
    ) {
        let app = self.handle().clone();
        self.library.tokio().spawn(async move {
            loop {
                match stream.recv().await {
                    Ok(value) => app.update(move |luma, tx| each(luma, value, tx)),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
    }
}
