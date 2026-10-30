use std::path::PathBuf;
use std::thread;

use crate::image;
use caudra_agent::{ImageMediaType, ImageSource};
use caudra_storage::media::MediaStore;

use crate::repaint::Dirty;

use super::App;

const IMAGE_NOT_SUPPORTED_MSG: &str = "Model does not support image input";

/// A picture still being read, from the clipboard or a pasted path.
pub(crate) type ImageLoad = flume::Receiver<Result<ImageSource, String>>;

impl App {
    pub(super) fn start_file_image_paste(&mut self, path: PathBuf, media_type: ImageMediaType) {
        if let Some(load) = self.load_file_image(path, media_type) {
            self.image_paste_rx.push(load);
        }
    }

    pub(super) fn start_image_paste(&mut self) {
        if let Some(load) = self.load_clipboard_image() {
            self.image_paste_rx.push(load);
        }
    }

    /// `None` when the model cannot read images, which the status bar says.
    pub(super) fn load_file_image(
        &mut self,
        path: PathBuf,
        media_type: ImageMediaType,
    ) -> Option<ImageLoad> {
        if !self.reads_images() {
            return None;
        }
        let msg = format!("Reading {}...", path.display());
        Some(self.spawn_image_load(msg, move || image::load_file_image(&path, media_type)))
    }

    /// `None` when the model cannot read images, which the status bar says.
    pub(super) fn load_clipboard_image(&mut self) -> Option<ImageLoad> {
        if !self.reads_images() {
            return None;
        }
        Some(self.spawn_image_load("Reading clipboard...".into(), image::load_clipboard_image))
    }

    fn reads_images(&mut self) -> bool {
        let vision = self.state.model.supports_vision();
        if !vision {
            self.status_bar.flash(IMAGE_NOT_SUPPORTED_MSG.into());
        }
        vision
    }

    fn spawn_image_load(
        &mut self,
        flash: String,
        f: impl FnOnce() -> Result<ImageSource, String> + Send + 'static,
    ) -> ImageLoad {
        let (tx, rx) = flume::bounded(1);
        let media = MediaStore::new(&self.storage);
        thread::spawn(move || {
            let _ = tx.send(f().map(|image| stored(image, &media)));
        });
        self.status_bar.flash(flash);
        rx
    }

    pub fn poll_image_paste(&mut self) -> Dirty {
        let mut dirty = Dirty::NO;
        let mut i = 0;
        while i < self.image_paste_rx.len() {
            let Ok(result) = self.image_paste_rx[i].try_recv() else {
                i += 1;
                continue;
            };
            self.image_paste_rx.swap_remove(i);
            dirty = Dirty::YES;
            if let Some(source) = self.landed_image(result) {
                self.active_input_box_mut().attach_image(source);
            }
        }
        dirty
    }

    /// The picture a finished load hands a composer, with what happened to
    /// it said on the status bar.
    pub(super) fn landed_image(
        &mut self,
        result: Result<ImageSource, String>,
    ) -> Option<ImageSource> {
        match result {
            Ok(source) if self.state.model.supports_vision() => {
                self.status_bar.flash("Image attached".into());
                Some(source)
            }
            Ok(_) => {
                self.status_bar.flash(IMAGE_NOT_SUPPORTED_MSG.into());
                None
            }
            Err(e) => {
                self.status_bar.flash(format!("Image paste failed: {e}"));
                None
            }
        }
    }
}

/// Stores a fresh attachment once, so the draft, the queue, the stash and the
/// agent all carry its reference. One the store refuses stays inline.
fn stored(mut image: ImageSource, media: &MediaStore) -> ImageSource {
    if let Err(error) = image.store_in(media) {
        tracing::warn!(media_type = image.media_type.mime(), %error, "image kept inline");
    }
    image
}
