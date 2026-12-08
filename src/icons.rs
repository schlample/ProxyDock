use crate::engine::{expand_env_vars, resolve_target};
use crate::models::{AppEntry, LaunchKind};
use image::codecs::png::PngEncoder;
use image::{ColorType, DynamicImage, ImageEncoder, Rgba, RgbaImage};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};

static ICON_CACHE: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, Vec<u8>>> {
    ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn invalidate_icon_cache(app_id: &str) {
    if let Ok(mut map) = cache().lock() {
        map.remove(app_id);
    }
}

/// Detect if a Squirrel / Electron versioned path like `...\Gemini\app-1.10.5\Gemini.exe`
/// has been superseded by a newer `...\Gemini\app-1.15.0\Gemini.exe`.
pub fn detect_squirrel_update(exe_path: &str) -> Option<String> {
    let expanded = expand_env_vars(exe_path.trim());
    let p = Path::new(&expanded);
    if p.exists() {
        return None;
    }
    let file_name = p.file_name()?.to_string_lossy().to_string();
    let parent = p.parent()?;
    let parent_name = parent.file_name()?.to_string_lossy().to_ascii_lowercase();
    let grandparent = parent.parent()?;

    // Check direct stub in grandparent or newest `app-*` sibling folder
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    if parent_name.starts_with("app-") {
        if let Ok(entries) = fs::read_dir(grandparent) {
            for entry in entries.flatten() {
                let ep = entry.path();
                if ep.is_dir() {
                    if let Some(dn) = ep.file_name().map(|s| s.to_string_lossy().to_ascii_lowercase())
                    {
                        if dn.starts_with("app-") {
                            let cand = ep.join(&file_name);
                            if cand.exists() {
                                let mtime = fs::metadata(&cand)
                                    .and_then(|m| m.modified())
                                    .unwrap_or(std::time::UNIX_EPOCH);
                                candidates.push((mtime, cand));
                            }
                        }
                    }
                }
            }
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates
        .first()
        .map(|(_, path)| path.to_string_lossy().to_string())
}

/// Returns `(png_bytes, is_full_bleed)`.
pub fn get_app_icon_png(app: &AppEntry) -> Option<Vec<u8>> {
    let key = format!(
        "{}|{:?}|{}|{}|{}",
        app.id, app.kind, app.executable_path, app.package_name, app.package_app_id
    );
    if let Ok(map) = cache().lock() {
        if let Some(bytes) = map.get(&key) {
            return Some(bytes.clone());
        }
    }

    let png = extract_uncached(app)?;
    if let Ok(mut map) = cache().lock() {
        map.insert(key, png.clone());
    }
    Some(png)
}

fn extract_uncached(app: &AppEntry) -> Option<Vec<u8>> {
    if app.kind == LaunchKind::Executable {
        let expanded = expand_env_vars(&app.executable_path);
        let actual_path = if Path::new(&expanded).exists() {
            expanded
        } else {
            detect_squirrel_update(&app.executable_path)?
        };
        let img = extract_exe_hicon_rgba(&actual_path, 96)?;
        encode_png(&img)
    } else {
        extract_packaged_icon(app)
    }
}

fn extract_packaged_icon(app: &AppEntry) -> Option<Vec<u8>> {
    // 1. Try reading crisp PNG asset directly from Appx install location if accessible
    if let Ok(target) = resolve_target(app) {
        let install_dir = Path::new(&target.working_directory);
        let direct_candidates = [
            install_dir.join("assets").join("icon.png"),
            install_dir.join("Assets").join("Square150x150Logo.scale-200.png"),
            install_dir.join("assets").join("Square150x150Logo.scale-200.png"),
            install_dir.join("Assets").join("Square44x44Logo.scale-200.png"),
            install_dir.join("assets").join("Square44x44Logo.scale-200.png"),
        ];
        for cand in &direct_candidates {
            if cand.exists() {
                if let Ok(dyn_img) = image::open(cand) {
                    let mut rgba = dyn_img
                        .resize_exact(96, 96, image::imageops::FilterType::Lanczos3)
                        .to_rgba8();
                    if is_pure_white_glyph(&rgba) {
                        rgba = composite_on_dark_squircle(&dyn_img, 96);
                    }
                    if let Some(bytes) = encode_png(&rgba) {
                        return Some(bytes);
                    }
                }
            }
        }

        // 2. Try Shell AUMID (`shell:AppsFolder\<PFN>!<AppId>`)
        if let (Some(pfn), Some(aid)) = (&target.package_family_name, &target.package_app_id) {
            let aumid = format!(r"shell:AppsFolder\{}!{}", pfn, aid);
            if let Some(shell_img) = extract_shell_item_rgba(&aumid, 128) {
                let cleaned = clean_shell_tile_plate(&shell_img);
                let resized = DynamicImage::ImageRgba8(cleaned)
                    .resize_exact(96, 96, image::imageops::FilterType::Lanczos3)
                    .to_rgba8();
                if let Some(bytes) = encode_png(&resized) {
                    return Some(bytes);
                }
            }
        }

        // 3. Fallback to package's executable icon
        if let Some(img) = extract_exe_hicon_rgba(&target.executable_path, 96) {
            return encode_png(&img);
        }
    }
    None
}

fn is_pure_white_glyph(img: &RgbaImage) -> bool {
    let mut visible = 0usize;
    let mut white = 0usize;
    for p in img.pixels() {
        if p[3] > 40 {
            visible += 1;
            if p[0] > 230 && p[1] > 230 && p[2] > 230 {
                white += 1;
            }
        }
    }
    visible > 60 && white * 100 / visible >= 92
}

fn composite_on_dark_squircle(glyph: &DynamicImage, size: u32) -> RgbaImage {
    let mut out = RgbaImage::new(size, size);
    let center = (size as f32 - 1.0) * 0.5;
    let half = size as f32 * 0.47;
    let radius = size as f32 * 0.23;

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 - center).abs() - (half - radius);
            let dy = (y as f32 - center).abs() - (half - radius);
            let dist = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt()
                + dx.min(0.0).max(dy.min(0.0))
                - radius;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                out.put_pixel(x, y, Rgba([20, 22, 28, (cov * 255.0).round() as u8]));
            }
        }
    }

    let inner = (size as f32 * 0.65).round() as u32;
    let offset = (size - inner) / 2;
    let mark = glyph
        .resize_exact(inner, inner, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    image::imageops::overlay(&mut out, &mark, offset as i64, offset as i64);
    out
}

fn clean_shell_tile_plate(src: &RgbaImage) -> RgbaImage {
    let (w, h) = src.dimensions();
    if w < 8 || h < 8 {
        return src.clone();
    }
    let c = src.get_pixel(1, 1);
    let sat_bg = c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2]);
    // Only strip if corner is an opaque neutral gray Windows Start plate
    if c[3] < 240 || sat_bg > 16 || c[0] < 35 || c[0] > 140 {
        return src.clone();
    }

    let mut stripped = RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let p = *src.get_pixel(x, y);
            let dr = (p[0] as i32 - c[0] as i32).abs() as f32;
            let dg = (p[1] as i32 - c[1] as i32).abs() as f32;
            let db = (p[2] as i32 - c[2] as i32).abs() as f32;
            let sat = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
            let dist = (dr * dr + dg * dg + db * db).sqrt();
            if sat < 15 && dist < 24.0 {
                stripped.put_pixel(x, y, Rgba([0, 0, 0, 0]));
            } else if sat < 28 && dist < 46.0 {
                let a = ((dist - 20.0) * 10.0).clamp(0.0, 255.0) as u8;
                stripped.put_pixel(x, y, Rgba([p[0], p[1], p[2], a]));
            } else {
                stripped.put_pixel(x, y, p);
            }
        }
    }

    // Add gentle 5% breathing margin
    let mut padded = RgbaImage::new(w, h);
    let inner_w = (w as f32 * 0.90).round() as u32;
    let inner_h = (h as f32 * 0.90).round() as u32;
    let ox = ((w - inner_w) / 2) as i64;
    let oy = ((h - inner_h) / 2) as i64;
    let scaled = DynamicImage::ImageRgba8(stripped)
        .resize_exact(inner_w, inner_h, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    image::imageops::overlay(&mut padded, &scaled, ox, oy);
    padded
}

fn encode_png(img: &RgbaImage) -> Option<Vec<u8>> {
    let mut buf = Vec::with_capacity(8192);
    let enc = PngEncoder::new(&mut buf);
    enc.write_image(img.as_raw(), img.width(), img.height(), ColorType::Rgba8.into())
        .ok()?;
    Some(buf)
}

#[link(name = "user32")]
extern "system" {
    fn PrivateExtractIconsW(
        szFileName: *const u16,
        nIconIndex: i32,
        cxIcon: i32,
        cyIcon: i32,
        phicon: *mut *mut core::ffi::c_void,
        piconid: *mut u32,
        nIcons: u32,
        flags: u32,
    ) -> u32;
}

fn extract_exe_hicon_rgba(path: &str, target_size: u32) -> Option<RgbaImage> {
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, DI_NORMAL};

    let mut wide: Vec<u16> = path.encode_utf16().collect();
    wide.push(0);

    let extract_dim = 128i32;
    unsafe {
        let mut hicon: *mut core::ffi::c_void = null_mut();
        let mut icon_id: u32 = 0;
        let count = PrivateExtractIconsW(
            wide.as_ptr(),
            0,
            extract_dim,
            extract_dim,
            &mut hicon,
            &mut icon_id,
            1,
            0,
        );
        if count == 0 || hicon.is_null() {
            return None;
        }

        let hdc = CreateCompatibleDC(null_mut());
        if hdc.is_null() {
            DestroyIcon(hicon);
            return None;
        }

        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = target_size as i32;
        bmi.bmiHeader.biHeight = -(target_size as i32); // top-down DIB
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits_ptr: *mut core::ffi::c_void = null_mut();
        let hbm = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0);
        if hbm.is_null() || bits_ptr.is_null() {
            DeleteDC(hdc);
            DestroyIcon(hicon);
            return None;
        }

        let old_obj = SelectObject(hdc, hbm);
        let byte_len = (target_size * target_size * 4) as usize;
        std::ptr::write_bytes(bits_ptr as *mut u8, 0, byte_len);

        let drawn = DrawIconEx(
            hdc,
            0,
            0,
            hicon,
            target_size as i32,
            target_size as i32,
            0,
            null_mut(),
            DI_NORMAL,
        );

        let mut out = None;
        if drawn != 0 {
            let slice = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len);
            let mut rgba = vec![0u8; byte_len];
            let mut any_alpha = false;
            for (src_px, dst_px) in slice.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
                dst_px[0] = src_px[2]; // R
                dst_px[1] = src_px[1]; // G
                dst_px[2] = src_px[0]; // B
                dst_px[3] = src_px[3]; // A
                if src_px[3] != 0 {
                    any_alpha = true;
                }
            }
            if !any_alpha {
                for px in rgba.chunks_exact_mut(4) {
                    if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                        px[3] = 255;
                    }
                }
            }
            out = RgbaImage::from_raw(target_size, target_size, rgba);
        }

        SelectObject(hdc, old_obj);
        DeleteObject(hbm);
        DeleteDC(hdc);
        DestroyIcon(hicon);
        out
    }
}

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct IShellItemImageFactoryVtbl {
    query_interface: unsafe extern "system" fn(*mut core::ffi::c_void, *const Guid, *mut *mut core::ffi::c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32,
    get_image: unsafe extern "system" fn(*mut core::ffi::c_void, u64, i32, *mut *mut core::ffi::c_void) -> i32,
}

#[repr(C)]
struct IShellItemImageFactoryRaw {
    vtbl: *const IShellItemImageFactoryVtbl,
}

#[link(name = "shell32")]
extern "system" {
    fn SHCreateItemFromParsingName(
        pszPath: *const u16,
        pbc: *const core::ffi::c_void,
        riid: *const Guid,
        ppv: *mut *mut IShellItemImageFactoryRaw,
    ) -> i32;
}

fn extract_shell_item_rgba(parsing_name: &str, size: u32) -> Option<RgbaImage> {
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, GetObjectW,
    };
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};

    const IID_ISHELL_ITEM_IMAGE_FACTORY: Guid = Guid {
        data1: 0xbcc18b79,
        data2: 0xba16,
        data3: 0x442f,
        data4: [0x80, 0xc4, 0x8a, 0x59, 0xc3, 0x0c, 0x46, 0x3b],
    };
    const SIIGBF_BIGGERSIZEOK: i32 = 0x01;
    const SIIGBF_ICONONLY: i32 = 0x04;

    let mut wide: Vec<u16> = parsing_name.encode_utf16().collect();
    wide.push(0);

    unsafe {
        let _ = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let mut factory: *mut IShellItemImageFactoryRaw = null_mut();
        let hr = SHCreateItemFromParsingName(
            wide.as_ptr(),
            null(),
            &IID_ISHELL_ITEM_IMAGE_FACTORY,
            &mut factory,
        );
        if hr != 0 || factory.is_null() {
            return None;
        }

        let packed_size: u64 = ((size as u64) << 32) | (size as u64);
        let mut hbm: *mut core::ffi::c_void = null_mut();
        let hr_img = ((*(*factory).vtbl).get_image)(
            factory as *mut core::ffi::c_void,
            packed_size,
            SIIGBF_BIGGERSIZEOK | SIIGBF_ICONONLY,
            &mut hbm,
        );
        ((*(*factory).vtbl).release)(factory as *mut core::ffi::c_void);

        if hr_img != 0 || hbm.is_null() {
            return None;
        }

        let mut bm: BITMAP = std::mem::zeroed();
        if GetObjectW(hbm, std::mem::size_of::<BITMAP>() as i32, &mut bm as *mut _ as *mut _) == 0
            || bm.bmWidth <= 0
            || bm.bmHeight <= 0
        {
            DeleteObject(hbm);
            return None;
        }

        let w = bm.bmWidth as u32;
        let h = bm.bmHeight.unsigned_abs();
        let hdc = CreateCompatibleDC(null_mut());
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w as i32;
        bmi.bmiHeader.biHeight = -(h as i32); // request top-down rows!
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(
            hdc,
            hbm,
            0,
            h,
            bgra.as_mut_ptr() as *mut _,
            &mut bmi,
            DIB_RGB_COLORS,
        );
        DeleteDC(hdc);
        DeleteObject(hbm);

        if lines == 0 {
            return None;
        }
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA -> RGBA
        }
        RgbaImage::from_raw(w, h, bgra)
    }
}
