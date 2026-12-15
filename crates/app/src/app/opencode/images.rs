use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader};
use std::io::{Cursor, Read};

const LIMIT: u64 = 10 * 1024 * 1024;

fn load(path: &Path) -> Result<Attachment, String> {
    if sensitive(path) {
        return Err("Этот файл исключён из вложений OpenCode".into());
    }
    let mut bytes = Vec::new();
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let label = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    encode(bytes, Some(label))
}

fn encode(mut bytes: Vec<u8>, name: Option<String>) -> Result<Attachment, String> {
    if name.is_none() && matches!(image::guess_format(&bytes), Ok(ImageFormat::Bmp)) {
        // Windows often exposes screenshots as uncompressed DIB bitmaps.
        let mut reader = ImageReader::with_format(Cursor::new(&bytes), ImageFormat::Bmp);
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let bitmap = reader
            .decode()
            .map_err(|_| "Не удалось прочитать снимок экрана")?;
        bytes.clear();
        bitmap
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .map_err(|e| e.to_string())?;
    }
    if bytes.len() as u64 > LIMIT {
        return Err("Изображение больше 10 МБ".into());
    }
    let format = match image::guess_format(&bytes) {
        Ok(f @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif)) => f,
        _ => return Err("Выберите изображение PNG, JPEG, WebP или GIF".into()),
    };
    ImageReader::with_format(Cursor::new(&bytes), format)
        .into_dimensions()
        .map_err(|_| "Повреждённое изображение")?;
    let label = name.unwrap_or_else(|| format!("Буфер обмена.{}", format.extensions_str()[0]));
    Ok(Attachment {
        label,
        block: json!({"type":"image","mimeType":format.to_mime_type(),"data":STANDARD.encode(bytes)}),
    })
}

impl Panel {
    pub(super) fn has_prompt(&self, c: &App) -> bool {
        !self.input.read(c).value().trim().is_empty()
            || self.attachments.iter().any(|a| a.block["type"] == "image")
    }
}

enum Source {
    Files(Vec<PathBuf>),
    Clipboard(Vec<u8>),
}

fn clipboard_source(item: ClipboardItem) -> Option<Source> {
    let mut image = None;
    for entry in item.into_entries() {
        match entry {
            ClipboardEntry::Image(i) => image = Some(Source::Clipboard(i.bytes)),
            ClipboardEntry::ExternalPaths(paths) if !paths.paths().is_empty() => {
                return Some(Source::Files(paths.paths().to_vec()));
            }
            _ => {}
        }
    }
    image
}

impl IdeApp {
    pub(super) fn paste_image(&mut self, w: &mut Window, c: &mut Context<Self>) {
        if let Some(source) = c.read_from_clipboard().and_then(clipboard_source) {
            c.stop_propagation();
            self.attach_images(async move { Some(source) }, w, c);
        } else {
            c.propagate();
        }
    }
    pub(super) fn drop_images(
        &mut self,
        paths: &ExternalPaths,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        let source = Source::Files(paths.paths().to_vec());
        self.attach_images(async move { Some(source) }, w, c);
    }
    pub(super) fn pick_image(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let receiver = c.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Прикрепить изображения".into()),
        });
        self.attach_images(
            async move { receiver.await.ok()?.ok()?.map(Source::Files) },
            w,
            c,
        );
    }
    fn attach_images(
        &mut self,
        source: impl Future<Output = Option<Source>> + 'static,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        let Some(panel) = self.opencode.as_ref() else {
            return;
        };
        let generation = self.project_generation;
        let session = panel.client.session.clone();
        let view = c.weak_entity();
        w.spawn(c, async move |c| {
            let Some(source) = source.await else { return };
            let results = smol::unblock(move || match source {
                Source::Clipboard(bytes) => vec![encode(bytes, None)],
                Source::Files(paths) => paths.iter().map(|path| load(path)).collect(),
            })
            .await;
            let _ = c.update(|w, c| {
                let _ = view.update(c, |this, c| {
                    let Some(panel) = &mut this.opencode else {
                        return;
                    };
                    if generation != this.project_generation || session != panel.client.session {
                        return;
                    }
                    let mut error = None;
                    for result in results {
                        match result {
                            Ok(mut image) => {
                                let name = image.label.clone();
                                let mut n = 2;
                                while panel.attachments.iter().any(|a| a.label == image.label) {
                                    image.label = format!("{name} ({n})");
                                    n += 1;
                                }
                                this.status = format!("Прикреплено: {}", image.label);
                                panel.attachments.push(image);
                            }
                            Err(e) => error = Some(e),
                        }
                    }
                    if let Some(e) = error {
                        this.status = format!("OpenCode · {e}");
                    }
                    if panel.visible {
                        panel.input.focus_handle(c).focus(w, c);
                    }
                    c.notify();
                });
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Engine, STANDARD, load};
    #[test]
    fn clipboard_bitmap_becomes_png_and_text_passes_through() {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(2, 2)
            .write_to(&mut bytes, image::ImageFormat::Bmp)
            .unwrap();
        let a = super::encode(bytes.into_inner(), None).unwrap();
        assert_eq!(a.block["mimeType"], "image/png");
        let png = STANDARD.decode(a.block["data"].as_str().unwrap()).unwrap();
        assert_eq!(image::guess_format(&png).unwrap(), image::ImageFormat::Png);
        assert!(super::clipboard_source(super::ClipboardItem::new_string("text".into())).is_none());
    }
    #[test]
    fn image_block_preserves_bytes_and_omits_local_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("скриншот.png");
        image::RgbImage::new(1, 1).save(&path).unwrap();
        let a = load(&path).unwrap();
        assert_eq!(a.label, "скриншот.png");
        assert_eq!(a.block["type"], "image");
        assert_eq!(a.block["mimeType"], "image/png");
        assert_eq!(
            STANDARD.decode(a.block["data"].as_str().unwrap()).unwrap(),
            std::fs::read(&path).unwrap()
        );
        std::fs::write(&path, "not an image").unwrap();
        assert!(load(&path).is_err());
    }
}
