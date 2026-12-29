// SPDX-License-Identifier: BUSL-1.1
//! Messages that are worked out where blocking holds nothing up.

use contracts_behaviors::Failed;
use contracts_behaviors::typed::{Answer, Source};

type Work<M> = Box<dyn FnOnce() -> Vec<M> + Send>;

/// Sends what `work` gives, one message after another, the last of which ends the conversation or its state.
pub(crate) struct Later<M> {
    work: Option<Work<M>>,
    said: std::vec::IntoIter<M>,
}

impl<M> Later<M> {
    pub(crate) fn of(work: impl FnOnce() -> Vec<M> + Send + 'static) -> Self {
        Self {
            work: Some(Box::new(work)),
            said: Vec::new().into_iter(),
        }
    }
}

impl<M: Send + 'static> Source<M> for Later<M> {
    fn next(&mut self) -> Answer<'_, M> {
        Box::pin(async move {
            if let Some(work) = self.work.take() {
                let said = tokio::task::spawn_blocking(work).await;
                self.said = said.map_err(|_| Failed::default())?.into_iter();
            }
            self.said.next().ok_or_else(Failed::default)
        })
    }
}

/// `text`, as far as a field of `most` bytes has room for it.
pub(crate) fn cut(text: &str, most: usize) -> String {
    text[..text.floor_char_boundary(most)].to_owned()
}
