//! The file type icons of the shell, one texture for each type.

use std::collections::HashMap;

use eframe::egui::{self, emath::GuiRounding, Color32, ColorImage, Rect, Sense, TextureHandle, TextureOptions, Ui};
use lsplus::filter::{entry_type, extension, EntryType};
use lsplus::index::attr;
use lsplus::ntfs::sys::type_icon;

use crate::widgets::badge;

/// After this many types, a new extension gets the icon of a file with no extension. Each new
/// type is one shell call on the UI thread and one texture, and names such as `log.20260101`
/// would give one type for each file.
const MAX_TYPES: usize = 256;

/// The side of a drawn icon, in points.
pub const ICON_SIZE: f32 = 16.0;

/// The entries that share one icon.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Kind {
    Folder,
    Link { folder: bool },
    /// The lower-case extension. Empty for a name with none.
    File(String),
}

impl Kind {
    fn of(attrs: u32, name: &str) -> Self {
        match entry_type(attrs) {
            EntryType::Dir => Self::Folder,
            EntryType::Link => Self::Link { folder: attrs & attr::DIRECTORY != 0 },
            EntryType::File => Self::File(extension(name).map(str::to_lowercase).unwrap_or_default()),
        }
    }

    /// The name and the attributes that stand for the type: the shell needs no real entry.
    fn sample(&self) -> (String, u32) {
        match self {
            Self::Folder => ("folder".into(), attr::DIRECTORY),
            Self::Link { folder } => {
                let base = if *folder { attr::DIRECTORY } else { attr::ARCHIVE };
                ("link".into(), base | attr::REPARSE_POINT)
            }
            Self::File(ext) if ext.is_empty() => ("file".into(), attr::ARCHIVE),
            Self::File(ext) => (format!("file.{ext}"), attr::ARCHIVE),
        }
    }
}

/// The loaded icons, for each type and pixel size. `None` is a type that the shell gave no icon
/// for: it is not asked again.
#[derive(Default)]
pub struct Icons {
    textures: HashMap<(Kind, u32), Option<TextureHandle>>,
}

impl Icons {
    /// Draws the icon of an entry. The painted type tile takes its place when there is no icon.
    pub fn show(&mut self, ui: &mut Ui, attrs: u32, name: &str) {
        let pixels = (ICON_SIZE * ui.ctx().pixels_per_point()).round() as u32;
        let ctx = ui.ctx().clone();
        let mut key = (Kind::of(attrs, name), pixels);
        // The limit is for file extensions of this pixel size. Folders and links always load.
        if matches!(key.0, Kind::File(_))
            && !self.textures.contains_key(&key)
            && self.textures.keys().filter(|(_, size)| *size == pixels).count() >= MAX_TYPES
        {
            key.0 = Kind::File(String::new());
        }
        let texture = self.textures.entry(key).or_insert_with_key(|(kind, pixels)| {
            let (sample, sample_attrs) = kind.sample();
            let icon = type_icon(&sample, sample_attrs, *pixels)?;
            let image = ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
            Some(ctx.load_texture(format!("icon {sample} {pixels}"), image, TextureOptions::LINEAR))
        });
        let Some(texture) = texture else {
            badge(ui, attrs, name);
            return;
        };
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ICON_SIZE, ICON_SIZE), Sense::hover());
        let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        let rect = rect.round_to_pixels(ui.ctx().pixels_per_point());
        ui.painter().image(texture.id(), rect, uv, Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_of_one_type_share_one_icon() {
        assert_eq!(Kind::of(attr::ARCHIVE, "A.PDF"), Kind::of(attr::ARCHIVE, "b.pdf"));
        assert_eq!(Kind::of(attr::DIRECTORY, "src.pdf"), Kind::Folder, "a folder is a folder");
        assert_eq!(Kind::of(attr::DIRECTORY | attr::REPARSE_POINT, "x"), Kind::Link { folder: true });
        assert_eq!(Kind::of(attr::ARCHIVE | attr::REPARSE_POINT, "x.txt"), Kind::Link { folder: false });
        assert_eq!(Kind::of(attr::ARCHIVE, ".gitignore"), Kind::File(String::new()));
        assert_eq!(Kind::of(attr::ARCHIVE, "Makefile").sample().0, "file");
    }
}
