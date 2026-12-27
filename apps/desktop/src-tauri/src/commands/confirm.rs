//! The Tauri half of `secret_confirm`: the native dialog behind the [`Confirm`] seam, kept as
//! managed state so the commands that grant, replace or remember an approval ask through one place.

use crate::secret_confirm::Confirm;
use std::sync::Arc;
use tauri::{AppHandle, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

/// The confirmation the commands use: the native dialog in the app, a fake in a test.
pub struct ConfirmPort(pub Arc<dyn Confirm>);

impl ConfirmPort {
    pub fn native<R: Runtime>(app: AppHandle<R>) -> Self {
        Self(Arc::new(Native(app)))
    }
}

struct Native<R: Runtime>(AppHandle<R>);

impl<R: Runtime> Confirm for Native<R> {
    /// Blocks until the person answers: call it from blocking code, never from the main thread.
    fn confirm(&self, title: &str, message: &str, yes: &str) -> bool {
        self.0
            .dialog()
            .message(message)
            .title(title)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                yes.to_string(),
                "Cancel".to_string(),
            ))
            .blocking_show()
    }
}
