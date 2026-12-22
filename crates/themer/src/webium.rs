use std::io::Write;

use anyhow::{Context, Result, ensure};
use flate2::{Compression, GzBuilder};

use crate::pak::{Pak, ZSTD_MAGIC, decode};

const LOADER: &str = include_str!("../../../runtime/theme.js");
const PATCH_MARKER: &str = "/* ChromeThemer bootstrap v1 */";

pub fn locate(pak: &Pak) -> Result<u16> {
    let mut html_found = false;
    let mut scripts = Vec::new();
    for (id, stored) in &pak.resources {
        let decoded = decode(stored).with_context(|| format!("Cannot decode resource {id}"))?;
        let Ok(source) = std::str::from_utf8(&decoded) else {
            continue;
        };
        html_found |= source.contains("<webui-browser-app") && source.contains("webui_browser.js");
        if source.contains("webui-browser-app") && source.contains("customElements.define(") {
            ensure!(
                !source.contains(PATCH_MARKER),
                "This archive is already patched; select its original backup"
            );
            scripts.push(*id);
        }
    }
    ensure!(
        html_found,
        "This resources.pak does not contain Webium's browser page"
    );
    ensure!(
        scripts.len() == 1,
        "Expected one Webium app module, found {}. This build is unsupported",
        scripts.len()
    );
    Ok(scripts[0])
}

pub fn patch(pak: &mut Pak, css: &str, script: Option<&str>) -> Result<u16> {
    let id = locate(pak)?;
    let stored = &pak.resources[&id];
    let source = String::from_utf8(decode(stored)?)?;
    let bootstrap = LOADER.replace("__CHROMETHEMER_CSS__", &serde_json::to_string(css)?);
    let mut patched = format!("{PATCH_MARKER}\n{bootstrap}\n{source}");
    if let Some(script) = script {
        patched.push_str("\n;(async () => {\nawait customElements.whenDefined('webui-browser-app');\nawait document.querySelector('webui-browser-app').updateComplete;\n");
        patched.push_str(script);
        patched.push_str(
            "\n})().catch(error => console.error('ChromeThemer userChrome.js:', error));\n",
        );
    }
    let encoded = if stored.starts_with(&[0x1f, 0x8b]) {
        let mut gzip = GzBuilder::new()
            .mtime(0)
            .write(Vec::new(), Compression::default());
        gzip.write_all(patched.as_bytes())?;
        gzip.finish()?
    } else if stored.starts_with(&[0x1e, 0x9b]) {
        let mut compressed = vec![0x1e, 0x9b];
        compressed.extend_from_slice(&(patched.len() as u64).to_le_bytes()[..6]);
        {
            let mut writer = brotli::CompressorWriter::new(&mut compressed, 4096, 6, 22);
            writer.write_all(patched.as_bytes())?;
        }
        compressed
    } else if stored.starts_with(ZSTD_MAGIC) {
        // Chrome requires the decompressed size in the Zstandard frame header.
        zstd::bulk::compress(patched.as_bytes(), 3)
            .context("Cannot encode Zstandard Webium module")?
    } else {
        patched.into_bytes()
    };
    pak.replace(id, encoded);
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unrelated_browser_archive_is_rejected() {
        let bytes = [5, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 18, 0, 0, 0];
        assert!(
            locate(&Pak::parse(&bytes).unwrap())
                .unwrap_err()
                .to_string()
                .contains("does not contain Webium")
        );
    }

    #[test]
    fn zstd_webium_resources_can_be_located_and_patched() {
        let empty = [5, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 18, 0, 0, 0];
        let mut pak = Pak::parse(&empty).unwrap();
        let html = b"<webui-browser-app></webui-browser-app><script type=\"module\" src=\"webui_browser.js\"></script>";
        let js = b"customElements.define('webui-browser-app', WebuiBrowserAppElement);";
        pak.resources
            .insert(42000, zstd::stream::encode_all(&html[..], 3).unwrap());
        pak.resources
            .insert(42001, zstd::stream::encode_all(&js[..], 3).unwrap());
        pak.resources.insert(42002, b"unrelated resource".to_vec());
        let original = pak.resources.clone();
        assert_eq!(locate(&pak).unwrap(), 42001);
        assert_eq!(
            patch(
                &mut pak,
                "body { color: red; }",
                Some("window.testTheme = true;")
            )
            .unwrap(),
            42001
        );
        let reopened = Pak::parse(&pak.encode().unwrap()).unwrap();
        assert_eq!(reopened.resources[&42000], original[&42000]);
        assert_eq!(reopened.resources[&42002], original[&42002]);
        assert!(reopened.resources[&42001].starts_with(ZSTD_MAGIC));
        let patched = String::from_utf8(decode(&reopened.resources[&42001]).unwrap()).unwrap();
        assert_eq!(
            zstd::zstd_safe::get_frame_content_size(&reopened.resources[&42001]).unwrap(),
            Some(patched.len() as u64)
        );
        assert!(patched.starts_with(PATCH_MARKER));
        assert!(patched.contains("body { color: red; }"));
        assert!(patched.contains(std::str::from_utf8(js).unwrap()));
        assert!(patched.contains("window.testTheme = true;"));
        assert!(
            locate(&reopened)
                .unwrap_err()
                .to_string()
                .contains("already patched")
        );
    }
}
