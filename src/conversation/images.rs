use hbb_common::{anyhow::anyhow, bail, ResultType};
use image::{io::Reader, DynamicImage, ImageFormat};
use std::{
    fs::{self, File}, io::{self, BufReader, Cursor, Write}, path::{Path, PathBuf},
};
use uuid::Uuid;

const MAX_PIXELS: u64 = 40_000_000;
const MAX_BYTES: u64 = 40 << 20;

fn dimensions(width: u32, height: u32) -> ResultType<()> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        bail!("图片尺寸超出预览范围");
    }
    Ok(())
}

fn drafts() -> PathBuf { super::peers_dir().join(".conversation-drafts") }

fn draft_path(path: &Path) -> bool {
    path.parent() == Some(drafts().as_path()) && path.extension().is_some_and(|ext| ext == "png")
        && path.file_stem().and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("截图-").or_else(|| name.strip_prefix("剪贴板-")))
            .is_some_and(|id| Uuid::parse_str(id).is_ok())
}

pub fn discard_draft(path: &Path) -> ResultType<()> {
    if !draft_path(path) { bail!("无效的图片草稿"); }
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

pub fn draft(screenshot: bool) -> ResultType<String> {
    let root = drafts();
    fs::create_dir_all(&root)?;
    let prefix = if screenshot { "截图" } else { "剪贴板" };
    let path = root.join(format!("{prefix}-{}.png", Uuid::new_v4()));
    let mut tmp = tempfile::Builder::new().suffix(".png").tempfile_in(&root)?;
    if screenshot {
        capture(tmp.as_file_mut(), &path)?;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        return Ok(path.to_string_lossy().into_owned());
    } else {
        match arboard::Clipboard::new()?.get_image()? {
            arboard::ImageData::Png(bytes) => {
                if bytes.len() as u64 > MAX_BYTES { bail!("剪贴板图片过大"); }
                let (width, height) = Reader::with_format(Cursor::new(&bytes), ImageFormat::Png).into_dimensions()?;
                dimensions(width, height)?;
                tmp.write_all(&bytes)?;
            }
            arboard::ImageData::Rgba(image) => {
                let (width, height) = (u32::try_from(image.width)?, u32::try_from(image.height)?);
                dimensions(width, height)?;
                if image.bytes.len() as u64 != 4 * u64::from(width) * u64::from(height) { bail!("剪贴板图片格式无效"); }
                repng::encode(tmp.as_file_mut(), width, height, &image.bytes)?;
            }
            _ => bail!("请选择 PNG 或位图图片"),
        }
    }
    tmp.persist_noclobber(&path)?;
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(windows)]
fn capture(output: &mut File, _: &Path) -> ResultType<()> {
    use scrap::dxgi::{gdi::CapturerGDI, Displays};
    let display = Displays::get_from_gdi().into_iter().find(|d| d.origin() == (0, 0))
        .ok_or_else(|| anyhow!("未找到本机主显示器"))?;
    let (width, height) = (display.width(), display.height());
    dimensions(width.try_into()?, height.try_into()?)?;
    let mut name = display.name().to_vec();
    name.push(0);
    let capture = CapturerGDI::new(&name, width, height).map_err(|e| anyhow!("{e}"))?;
    let mut rgba = Vec::new();
    capture.frame(&mut rgba).map_err(|e| anyhow!("{e}"))?;
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    repng::encode(output, width as u32, height as u32, &rgba)?;
    Ok(())
}

#[cfg(not(windows))]
fn capture(_: &mut File, path: &Path) -> ResultType<()> {
    #[cfg(target_os = "macos")]
    let (program, args) = ("/usr/sbin/screencapture", &["-i", "-t", "png"][..]);
    #[cfg(target_os = "linux")]
    let (program, args) = ("gnome-screenshot", &["-a", "-f"][..]);
    let result = std::process::Command::new(program).args(args).arg(path).status()?;
    if !result.success() || !path.is_file() {
        discard_draft(path)?;
        bail!("未完成本机截图");
    }
    Ok(())
}

fn thumbnail_path(journal: &Path, id: &Uuid) -> PathBuf {
    journal.with_extension("previews").join(format!("{id}.png"))
}

pub(super) fn forget_thumbnail(journal: &Path, row: &super::ConversationRecord) -> io::Result<()> {
    if !matches!(row.kind.as_str(), super::KIND_FILE | super::KIND_SCREENSHOT) { return Ok(()); }
    if let Ok(id) = Uuid::parse_str(&row.id) {
        match fs::remove_file(thumbnail_path(journal, &id)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            result => result?,
        }
    }
    Ok(())
}

fn read_image(path: &Path) -> ResultType<DynamicImage> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_BYTES { bail!("图片过大或不可用"); }
    let reader = Reader::new(BufReader::new(&file)).with_guessed_format()?;
    let format = reader.format().ok_or_else(|| anyhow!("未知图片格式"))?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif) {
        bail!("此格式不支持缩略图");
    }
    let (width, height) = reader.into_dimensions()?;
    dimensions(width, height)?;
    use std::io::Seek;
    (&file).rewind()?;
    Ok(Reader::with_format(BufReader::new(file), format).decode()?)
}

pub fn thumbnail(peer: &str, entry: &str, outgoing: Option<&Path>) -> ResultType<Vec<u8>> {
    let id = Uuid::parse_str(entry)?;
    let journal = super::file_for(peer);
    let cache = thumbnail_path(&journal, &id);
    if let Ok(image) = fs::read(&cache) { return Ok(image); }
    // A received filename in a message is display text. Only the local file
    // transfer receipt identifies the destination that actually received bytes.
    let source = match outgoing {
        Some(path) => path.to_owned(),
        None => {
            let receipt = super::agent::Tools::new(Default::default()).find_record(peer, "attachments", entry)
                .map_err(|e| anyhow!(e))?;
            let path = PathBuf::from(receipt["files"][0].as_str().ok_or_else(|| anyhow!("接收文件不可用"))?);
            if fs::canonicalize(&path)? != path { bail!("接收文件位置已更改"); }
            path
        }
    };
    let image = read_image(&source)?.thumbnail(320, 200);
    let mut output = Cursor::new(Vec::new());
    image.write_to(&mut output, ImageFormat::Png)?;
    let bytes = output.into_inner();
    let _guard = super::journal::lock(&journal)?;
    if !super::load(peer).iter().any(|r| r.id == entry && matches!(r.kind.as_str(), super::KIND_FILE | super::KIND_SCREENSHOT)) {
        bail!("图片记录已删除");
    }
    let dir = journal.with_extension("previews");
    fs::create_dir_all(&dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(&bytes)?;
    tmp.persist(cache)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{append, clear, test_support::StoreDir, ConversationRecord, DIR_IN, KIND_FILE, STATUS_RECEIVED};

    #[test]
    fn previews_use_the_recorded_file_and_survive_the_original_moving() {
        let _store = StoreDir::new("chat-thumbnail");
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("actual.png");
        image::RgbaImage::new(640, 320).save(&original).unwrap();
        let entry = append("peer", ConversationRecord {
            dir: DIR_IN.into(), status: STATUS_RECEIVED.into(), kind: KIND_FILE.into(),
            items: vec!["other.png".into()], ..Default::default()
        }).unwrap();
        assert!(thumbnail("peer", &entry.id, None).is_err());
        super::super::agent::save_attachments("peer", &entry.id, std::iter::once(original.clone())).unwrap();
        let bytes = thumbnail("peer", &entry.id, None).unwrap();
        assert_eq!(Reader::with_format(Cursor::new(&bytes), ImageFormat::Png).into_dimensions().unwrap(), (320, 160));
        fs::remove_file(original).unwrap();
        assert_eq!(thumbnail("peer", &entry.id, None).unwrap(), bytes);
        clear("peer").unwrap();
        assert!(thumbnail("peer", &entry.id, None).is_err());
    }

    #[test]
    fn discard_only_removes_a_managed_image_draft() {
        let _store = StoreDir::new("chat-drafts");
        let root = drafts();
        fs::create_dir_all(&root).unwrap();
        let unrelated = root.join("drawing.png");
        fs::write(&unrelated, b"keep").unwrap();
        assert!(discard_draft(&unrelated).is_err());
        let draft = root.join(format!("截图-{}.png", Uuid::new_v4()));
        fs::write(&draft, b"png").unwrap();
        discard_draft(&draft).unwrap();
        assert!(!draft.exists() && unrelated.exists());
        assert!(dimensions(50000, 50000).is_err());
    }
}
