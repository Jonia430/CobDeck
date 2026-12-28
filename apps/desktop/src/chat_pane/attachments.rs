use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cob_server_protocol::{ChatImage, MAX_CHAT_IMAGE_DATA};
use gpui_kit::{ClipboardEntry, ExternalPaths};
use std::io::Cursor;

pub(super) struct Attachment {
    pub name: String,
    pub image: Option<ChatImage>,
    pub preview: Option<std::sync::Arc<gpui_kit::Image>>,
}

type Picture = (ChatImage, std::sync::Arc<gpui_kit::Image>);

fn encode(bytes: Vec<u8>) -> Result<Picture, String> {
    use image::ImageFormat::*;
    let format = image::guess_format(&bytes).map_err(|e| e.to_string())?;
    let (mime, data) = match format {
        Png => ("image/png", bytes),
        Jpeg => ("image/jpeg", bytes),
        WebP => ("image/webp", bytes),
        Gif => ("image/gif", bytes),
        Bmp => {
            let mut reader = image::ImageReader::with_format(Cursor::new(bytes), Bmp);
            let mut limits = image::Limits::default();
            limits.max_alloc = Some(128 * 1024 * 1024);
            reader.limits(limits);
            let mut out = Cursor::new(Vec::new());
            reader
                .decode()
                .and_then(|img| img.write_to(&mut out, Png))
                .map_err(|e| e.to_string())?;
            ("image/png", out.into_inner())
        }
        _ => return Err("Unsupported clipboard image format".into()),
    };
    if data.len() > MAX_CHAT_IMAGE_DATA * 3 / 4 {
        return Err("Image exceeds 7.5 MiB".into());
    }
    use cob_fs::image::{ImageProbe, probe_bytes};
    if !matches!(probe_bytes(&data, Default::default()), ImageProbe::Ok(_)) {
        return Err("Image is invalid or exceeds preview limits".into());
    }
    let format = match format {
        Jpeg => gpui_kit::ImageFormat::Jpeg,
        WebP => gpui_kit::ImageFormat::Webp,
        Gif => gpui_kit::ImageFormat::Gif,
        _ => gpui_kit::ImageFormat::Png,
    };
    let image = ChatImage {
        mime: mime.into(),
        data: STANDARD.encode(&data),
    };
    Ok((
        image,
        std::sync::Arc::new(gpui_kit::Image::from_bytes(format, data)),
    ))
}

impl ChatPane {
    pub(super) fn composed_text(&self, cx: &App) -> String {
        let mut text = self.input.read(cx).value().to_string();
        for file in &self.attachments {
            if !text.is_empty() {
                text.push('\n');
            }
            if file.image.is_some() {
                text.push_str(&format!("[{}]", file.name));
            } else {
                text.push_str(&format!("@{}", serde_json::to_string(&file.name).unwrap()));
            }
        }
        text
    }

    fn add_attachment(&mut self, name: String, picture: Option<Picture>, cx: &mut Context<Self>) {
        let (image, preview) = picture.unzip();
        if self.attachments.iter().any(|a| a.name == name) {
            return;
        }
        if self.attachments.len() >= 16
            || self
                .attachments
                .iter()
                .filter_map(|a| a.image.as_ref())
                .chain(image.iter())
                .map(|i| i.data.len())
                .sum::<usize>()
                > MAX_CHAT_IMAGE_DATA
        {
            self.error = Some(tr("最多添加 16 个附件，图片合计不超过 7.5 MiB"));
        } else {
            self.attachments.push(Attachment {
                name,
                image,
                preview,
            });
        }
        cx.notify();
    }

    pub(super) fn pick_files(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.external(&ExternalPaths(paths.into()), cx)
                });
            }
        })
        .detach();
    }

    pub(super) fn external(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let paths = paths
            .paths()
            .iter()
            .map(|path| {
                let path = if self.backend.is_remote() {
                    path.as_path()
                } else {
                    path.strip_prefix(&self.root).unwrap_or(path)
                };
                path.to_string_lossy().replace('\\', "/")
            })
            .collect::<Vec<_>>();
        self.attach_paths(&paths, true, cx);
    }

    pub(super) fn attach_paths(
        &mut self,
        paths: &[String],
        external: bool,
        cx: &mut Context<Self>,
    ) {
        let mut pictures = Vec::new();
        for name in paths {
            if self.attachments.len() + pictures.len() >= 16 {
                self.error = Some(tr("最多添加 16 个附件，图片合计不超过 7.5 MiB"));
                cx.notify();
                break;
            }
            let path = std::path::Path::new(name);
            let ext = path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            if matches!(
                ext.as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
            ) {
                pictures.push(name.clone());
            } else if external && self.backend.is_remote() {
                self.error = Some(tr("远程对话请拖入工作区文件或粘贴图片"));
                cx.notify();
            } else {
                self.add_attachment(name.clone(), None, cx);
            }
        }
        if pictures.is_empty() {
            return;
        }
        let backend = self.backend.clone();
        self.processing += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            for name in pictures {
                let path = name.clone();
                let source = backend.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let bytes = if external && std::path::Path::new(&path).is_absolute() {
                            use std::io::Read;
                            let mut bytes = vec![];
                            std::fs::File::open(&path)
                                .and_then(|file| {
                                    file.take(128 * 1024 * 1024 + 1).read_to_end(&mut bytes)
                                })
                                .map_err(|e| e.to_string())?;
                            bytes
                        } else {
                            match &source {
                                Backend::Local(fs) => fs.read_bytes(&path),
                                Backend::Server(_) => source
                                    .read_remote_image(&path)
                                    .resolve()
                                    .await
                                    .map(|img| img.bytes),
                            }
                            .map_err(|e| e.to_string())?
                        };
                        encode(bytes)
                    })
                    .await;
                if this
                    .update(cx, |this, cx| match result {
                        Ok(img) => this.add_attachment(name, Some(img), cx),
                        Err(error) => {
                            this.error = Some(format!("{name} · {error}"));
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.processing -= 1;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        for entry in item.into_entries() {
            match entry {
                ClipboardEntry::ExternalPaths(paths) => self.external(&paths, cx),
                ClipboardEntry::Image(image) => {
                    if self.processing >= 2 || image.bytes.len() > 128 * 1024 * 1024 {
                        self.error = Some(tr("图片过大或仍在处理上一张图片"));
                        cx.notify();
                    } else {
                        self.processing += 1;
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let result = cx
                                .background_executor()
                                .spawn(async move { encode(image.bytes) })
                                .await;
                            let _ = this.update(cx, |this, cx| {
                                this.processing -= 1;
                                match result {
                                    Ok(img) => {
                                        let ext = img.0.mime.trim_start_matches("image/");
                                        this.add_attachment(
                                            format!("clipboard-{:x}.{ext}", image.id),
                                            Some(img),
                                            cx,
                                        );
                                    }
                                    Err(error) => this.error = Some(error),
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                }
                _ => continue,
            }
            cx.stop_propagation();
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_clipboard_bmp_is_encoded_as_png() {
        let mut buf = Cursor::new(vec![]);
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut buf, image::ImageFormat::Bmp)
            .unwrap();
        let (img, _) = encode(buf.into_inner()).unwrap();
        assert_eq!(img.mime, "image/png");
        let bytes = STANDARD.decode(img.data).unwrap();
        assert_eq!(
            image::guess_format(&bytes).unwrap(),
            image::ImageFormat::Png
        );
        assert!(encode(vec![0, 1, 2]).is_err());
    }
}
