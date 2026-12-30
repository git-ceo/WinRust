//! Browser URL drops (address bar, links): Windows' `UniformResourceLocatorW` / `text/x-moz-url`
//! formats become a `.url` Internet shortcut in the destination folder.
use std::{fs, path::{Path, PathBuf}};
use windows::{core::*, Win32::System::{Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL}, DataExchange::RegisterClipboardFormatW, Memory::{GlobalLock, GlobalSize, GlobalUnlock}, Ole::{ReleaseStgMedium, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK}}};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UrlDrop { pub url: String, pub title: Option<String> }

/// The effect offered to the drag source: copy when allowed, else link. Never move.
pub(super) fn effect(allowed: u32) -> DROPEFFECT {
    if allowed & DROPEFFECT_COPY.0 != 0 { DROPEFFECT_COPY } else { DROPEFFECT(allowed & DROPEFFECT_LINK.0) }
}

/// A URL carried by a browser drag, with the page title when the source provided one.
pub(super) fn from_data_object(o: &IDataObject) -> Option<UrlDrop> {
    let moz = clipboard_text(o, w!("text/x-moz-url")).and_then(|s| parse_moz(&s));
    let url = clipboard_text(o, w!("UniformResourceLocatorW"))
        .and_then(|s| valid_url(&s))
        .or_else(|| clipboard_ansi(o, w!("UniformResourceLocator")).and_then(|s| valid_url(&s)))
        .or_else(|| moz.as_ref().map(|m| m.url.clone()))?;
    let title = moz.and_then(|m| if m.url == url { m.title } else { None });
    Some(UrlDrop { url, title })
}

fn clipboard_text(o: &IDataObject, name: PCWSTR) -> Option<String> {
    let bytes = clipboard_bytes(o, name)?;
    let words: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    (!words.is_empty()).then(|| String::from_utf16_lossy(&words))
}

fn clipboard_ansi(o: &IDataObject, name: PCWSTR) -> Option<String> {
    let bytes = clipboard_bytes(o, name)?;
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

fn clipboard_bytes(o: &IDataObject, name: PCWSTR) -> Option<Vec<u8>> {
    unsafe {
        let fmt = FORMATETC { cfFormat: RegisterClipboardFormatW(name) as u16, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        let mut med = o.GetData(&fmt).ok()?;
        let hg = med.u.hGlobal;
        let p = GlobalLock(hg) as *const u8;
        if p.is_null() { ReleaseStgMedium(&mut med); return None; }
        let bytes = std::slice::from_raw_parts(p, GlobalSize(hg)).to_vec();
        let _ = GlobalUnlock(hg);
        ReleaseStgMedium(&mut med);
        Some(bytes)
    }
}

fn parse_moz(text: &str) -> Option<UrlDrop> {
    let (url, rest) = text.split_once('\n')?;
    let url = valid_url(url)?;
    let title = rest.trim_matches(['\r', '\0']).trim();
    Some(UrlDrop { url, title: (!title.is_empty()).then(|| title.lines().next().unwrap_or(title).to_string()) })
}

fn valid_url(raw: &str) -> Option<String> {
    let u = raw.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if u.is_empty() || u.len() > 8192 || u.chars().any(char::is_control) { return None; }
    let (scheme, rest) = u.split_once(':')?;
    let ok = scheme.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    (ok && !rest.is_empty()).then(|| u.to_string())
}

fn host_of(url: &str) -> &str {
    let rest = url.split_once(':').map_or(url, |(_, r)| r).trim_start_matches('/');
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or(authority);
    if host.is_empty() { rest } else { host }
}

fn sanitize(raw: &str) -> String {
    let replaced: String = raw.trim().chars().map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '-' } else { c }).take(120).collect();
    replaced.trim_end_matches([' ', '.']).to_string()
}

fn reserved(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    let base = upper.split('.').next().unwrap_or(&upper);
    matches!(base, "CON" | "PRN" | "AUX" | "NUL") || (base.len() == 4 && (base.starts_with("COM") || base.starts_with("LPT")) && (b'1'..=b'9').contains(&base.as_bytes()[3]))
}

pub(super) fn file_name(d: &UrlDrop) -> String {
    let candidate = d.title.as_deref().map(sanitize).filter(|s| !s.is_empty()).unwrap_or_else(|| sanitize(host_of(&d.url)));
    let mut stem = if candidate.is_empty() { sanitize(d.title.as_deref().unwrap_or(&d.url)) } else { candidate };
    if stem.is_empty() { stem = "Internet Shortcut".to_string(); }
    if reserved(&stem) { stem.insert(0, '_'); }
    format!("{stem}.url")
}

pub(super) fn create(d: &UrlDrop, dest: &Path) -> std::result::Result<PathBuf, String> {
    let path = crate::jobs::free_name(dest, &file_name(d), false);
    let body = format!("[InternetShortcut]\r\nURL={}\r\n", d.url);
    fs::write(&path, body.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{Foundation::*, System::{Com::*, Memory::{GMEM_MOVEABLE, GlobalAlloc}, Ole::*}};

    #[implement(IDataObject)]
    struct ChromeUrl { cf_url: u16, cf_moz: u16 }

    impl IDataObject_Impl for ChromeUrl_Impl {
        fn GetData(&self, f: *const FORMATETC) -> Result<STGMEDIUM> {
            let f = unsafe { &*f };
            let text: &str = if f.cfFormat == self.cf_url { "https://example.com/page" } else if f.cfFormat == self.cf_moz { "https://example.com/page\nExample Page" } else { return Err(DV_E_FORMATETC.into()); };
            if (f.tymed & TYMED_HGLOBAL.0 as u32) == 0 { return Err(DV_E_FORMATETC.into()); }
            unsafe {
                let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
                let hg = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2)?;
                let p = GlobalLock(hg) as *mut u16;
                std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                let _ = GlobalUnlock(hg);
                Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: hg }, pUnkForRelease: std::mem::ManuallyDrop::new(None) })
            }
        }
        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> { Err(E_NOTIMPL.into()) }
        fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT {
            let f = unsafe { &*f };
            if (f.cfFormat == self.cf_url || f.cfFormat == self.cf_moz) && (f.tymed & TYMED_HGLOBAL.0 as u32) != 0 { S_OK } else { DV_E_FORMATETC }
        }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
            unsafe { if !out.is_null() { (*out).ptd = std::ptr::null_mut(); } }
            DATA_S_SAMEFORMATETC
        }
        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> { Ok(()) }
        fn EnumFormatEtc(&self, _: u32) -> Result<IEnumFORMATETC> { Err(E_NOTIMPL.into()) }
        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<'_, IAdviseSink>) -> Result<u32> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
        fn DUnadvise(&self, _: u32) -> Result<()> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
        fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
    }

    #[test]
    fn url_formats_become_a_named_internet_shortcut() {
        unsafe { let _ = OleInitialize(None); }
        let data: IDataObject = ChromeUrl {
            cf_url: unsafe { RegisterClipboardFormatW(w!("UniformResourceLocatorW")) as u16 },
            cf_moz: unsafe { RegisterClipboardFormatW(w!("text/x-moz-url")) as u16 },
        }.into();
        let got = from_data_object(&data).expect("URL data object");
        assert_eq!(got, UrlDrop { url: "https://example.com/page".into(), title: Some("Example Page".into()) });
        let dir = std::env::temp_dir().join(format!("rust-explorer-url-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let made = create(&got, &dir).unwrap();
        assert_eq!(made.file_name().unwrap(), "Example Page.url");
        assert_eq!(std::fs::read_to_string(&made).unwrap(), "[InternetShortcut]\r\nURL=https://example.com/page\r\n");
        let again = create(&got, &dir).unwrap();
        assert_eq!(again.file_name().unwrap(), "Example Page (2).url");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_are_sanitized_and_plain_text_is_not_a_url() {
        let d = |title: Option<&str>, url: &str| file_name(&UrlDrop { url: url.into(), title: title.map(Into::into) });
        assert_eq!(d(Some("A/B: C?"), "https://x.test/"), "A-B- C-.url");
        assert_eq!(d(None, "https://www.example.com:8080/a?b=1"), "www.example.com-8080.url");
        assert_eq!(d(Some("CON"), "https://x.test/"), "_CON.url");
        assert_eq!(d(Some("   "), "https://x.test/"), "x.test.url");
        assert_eq!(valid_url("https://example.com/page"), Some("https://example.com/page".into()));
        for bad in ["", "just some text", "https://x.test/\r\nURL=bad", "javascript :x", ":x"] { assert_eq!(valid_url(bad), None, "{bad:?}"); }
        assert_eq!(parse_moz("https://x.test/\nTitle\r\n"), Some(UrlDrop { url: "https://x.test/".into(), title: Some("Title".into()) }));
        assert_eq!(parse_moz("not a url\nTitle"), None);
    }
}
