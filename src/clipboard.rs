use anyhow::{anyhow, Context, Result};
use std::sync::Mutex;

/// Text clipboard backend used by the HTTP API.
///
/// Implementations must be safe to share across threads because the server
/// calls them from blocking worker threads.
pub trait Clipboard: Send + Sync {
    fn get_text(&self) -> Result<String>;
    fn set_text(&self, text: &str) -> Result<()>;
}

/// System clipboard backed by `arboard`.
///
/// The underlying handle is created lazily and guarded by a mutex so server
/// startup does not fail on machines where the clipboard is not reachable.
pub struct SystemClipboard {
    inner: Mutex<Option<arboard::Clipboard>>,
}

impl SystemClipboard {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    fn with_clipboard<T>(
        &self,
        operation: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
    ) -> Result<T> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow!("clipboard lock poisoned"))?;
        if guard.is_none() {
            *guard = Some(arboard::Clipboard::new().context("failed to open system clipboard")?);
        }
        let clipboard = guard
            .as_mut()
            .ok_or_else(|| anyhow!("clipboard is not initialized"))?;
        operation(clipboard).context("system clipboard operation failed")
    }
}

impl Default for SystemClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Clipboard for SystemClipboard {
    fn get_text(&self) -> Result<String> {
        self.with_clipboard(|clipboard| clipboard.get_text())
    }

    fn set_text(&self, text: &str) -> Result<()> {
        let text = text.to_owned();
        self.with_clipboard(move |clipboard| clipboard.set_text(text))
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// In-memory backend for tests; never touches the real system clipboard.
    #[derive(Default)]
    pub(crate) struct MemoryClipboard {
        text: Mutex<Option<String>>,
    }

    impl MemoryClipboard {
        pub(crate) fn new() -> Self {
            Self::default()
        }
    }

    impl Clipboard for MemoryClipboard {
        fn get_text(&self) -> Result<String> {
            self.text
                .lock()
                .expect("clipboard text lock")
                .clone()
                .ok_or_else(|| anyhow!("clipboard is empty"))
        }

        fn set_text(&self, text: &str) -> Result<()> {
            *self.text.lock().expect("clipboard text lock") = Some(text.to_owned());
            Ok(())
        }
    }
}
