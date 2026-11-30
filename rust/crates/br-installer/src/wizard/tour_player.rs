// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Draws the feature tour on the Progress page: the slide's title and text, its GIF (decoded
//! with WIC, scaled to the picture box) and a counter, with Back and Next.
//!
//! GIFs must be recorded as full frames (no partial-rectangle optimisation), 10 fps.

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, COLOR_WINDOW, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, FillRect, GetSysColorBrush, HBITMAP,
    HDC, HGDIOBJ, InvalidateRect, SRCCOPY, SelectObject,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGR, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetDlgItem, SPI_GETCLIENTAREAANIMATION, SW_HIDE, SW_SHOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, ShowWindow, SystemParametersInfoW,
};
use windows::core::BOOL;

use crate::wizard::ids::{
    IDC_TOUR_BACK, IDC_TOUR_COUNTER, IDC_TOUR_IMAGE, IDC_TOUR_NEXT, IDC_TOUR_TEXT, IDC_TOUR_TITLE,
};
use crate::wizard::tour::{TOUR_DIR, TOUR_JSON, TourDeck, TourState, parse_tour};

/// Most frames kept per slide (12 s at 10 fps).
const MAX_FRAMES: u32 = 120;
const CONTROLS: [u16; 6] = [
    IDC_TOUR_IMAGE,
    IDC_TOUR_TITLE,
    IDC_TOUR_TEXT,
    IDC_TOUR_BACK,
    IDC_TOUR_NEXT,
    IDC_TOUR_COUNTER,
];

pub struct TourPlayer {
    deck: TourDeck,
    pub state: TourState,
    exe: std::path::PathBuf,
    frames: Vec<HBITMAP>,
    frame_size: (i32, i32),
}

/// Windows "Animation effects" off counts as Limited Motion: slides show their first frame.
fn animations_off() -> bool {
    let mut on = BOOL(1);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(std::ptr::from_mut(&mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && !on.as_bool()
}

impl TourPlayer {
    /// The deck from the payload, or `None` when it is missing or invalid (no tour then).
    pub fn load(exe: &Path) -> Option<Self> {
        let json = crate::payload::read_payload_entry(exe, TOUR_JSON).ok()??;
        // A deck that fails its checks is simply not shown.
        let deck = parse_tour(&String::from_utf8(json).ok()?).ok()?;
        let state = TourState::new(deck.slides.len(), deck.slide_ms, animations_off());
        Some(Self {
            deck,
            state,
            exe: exe.to_path_buf(),
            frames: Vec::new(),
            frame_size: (0, 0),
        })
    }

    pub fn show(&mut self, page: HWND, visible: bool) {
        for id in CONTROLS {
            if let Ok(h) = unsafe { GetDlgItem(Some(page), i32::from(id)) } {
                let _ = unsafe { ShowWindow(h, if visible { SW_SHOW } else { SW_HIDE }) };
            }
        }
        if visible {
            self.load_slide(page);
        } else {
            self.free_frames();
        }
    }

    pub fn go(&mut self, page: HWND, delta: isize) {
        self.state.go(delta);
        self.load_slide(page);
    }

    /// Called every `FRAME_MS` by the page timer.
    pub fn on_timer(&mut self, page: HWND) {
        let t = self.state.tick(crate::wizard::tour::FRAME_MS);
        if t.slide {
            self.load_slide(page);
        } else if t.frame {
            invalidate(page, IDC_TOUR_IMAGE);
        }
    }

    fn load_slide(&mut self, page: HWND) {
        let slide = self.deck.slides[self.state.index].clone();
        set_text(page, IDC_TOUR_TITLE, &slide.title);
        set_text(page, IDC_TOUR_TEXT, &slide.text);
        set_text(page, IDC_TOUR_COUNTER, &self.state.counter());
        // The picture's window text is its screen-reader name.
        set_text(page, IDC_TOUR_IMAGE, &slide.alt);
        self.free_frames();
        let (w, h) = control_size(page, IDC_TOUR_IMAGE);
        let name = format!("{TOUR_DIR}/{}", slide.image);
        let max = if self.state.still { 1 } else { MAX_FRAMES };
        // A missing or unreadable GIF leaves a text-only slide.
        if let Ok(Some(bytes)) = crate::payload::read_payload_entry(&self.exe, &name)
            && let Ok((frames, size)) = decode_gif(&bytes, w, h, max)
        {
            self.frames = frames;
            self.frame_size = size;
        }
        self.state.frames = self.frames.len().max(1);
        invalidate(page, IDC_TOUR_IMAGE);
    }

    fn free_frames(&mut self) {
        for b in self.frames.drain(..) {
            let _ = unsafe { DeleteObject(HGDIOBJ(b.0)) };
        }
    }

    /// `WM_DRAWITEM` for the picture box: the current frame, centred on the window colour.
    pub fn draw(&self, dis: &DRAWITEMSTRUCT) {
        let rc = dis.rcItem;
        unsafe {
            FillRect(dis.hDC, &rc, GetSysColorBrush(COLOR_WINDOW));
        }
        let Some(bmp) = self
            .frames
            .get(self.state.frame.min(self.frames.len().saturating_sub(1)))
        else {
            return;
        };
        let (fw, fh) = self.frame_size;
        let x = rc.left + ((rc.right - rc.left) - fw) / 2;
        let y = rc.top + ((rc.bottom - rc.top) - fh) / 2;
        blit(dis.hDC, *bmp, x, y, fw, fh);
    }
}

impl Drop for TourPlayer {
    fn drop(&mut self) {
        self.free_frames();
    }
}

fn blit(dc: HDC, bmp: HBITMAP, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let mem = CreateCompatibleDC(Some(dc));
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        let _ = BitBlt(dc, x, y, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
    }
}

fn set_text(page: HWND, id: u16, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetDlgItemTextW(
            page,
            i32::from(id),
            windows::core::PCWSTR(wide.as_ptr()),
        );
    }
}

fn invalidate(page: HWND, id: u16) {
    if let Ok(h) = unsafe { GetDlgItem(Some(page), i32::from(id)) } {
        let _ = unsafe { InvalidateRect(Some(h), None, false) };
    }
}

fn control_size(page: HWND, id: u16) -> (u32, u32) {
    let mut rc = RECT::default();
    if let Ok(h) = unsafe { GetDlgItem(Some(page), i32::from(id)) } {
        let _ = unsafe { GetClientRect(h, &mut rc) };
    }
    (
        (rc.right - rc.left).max(1) as u32,
        (rc.bottom - rc.top).max(1) as u32,
    )
}

/// The size that fits `src` into `box_` keeping its aspect.
pub fn fit(src: (u32, u32), box_: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (src.0.max(1) as u64, src.1.max(1) as u64);
    let (bw, bh) = (box_.0.max(1) as u64, box_.1.max(1) as u64);
    if sw * bh > sh * bw {
        (bw as u32, ((sh * bw) / sw).max(1) as u32)
    } else {
        (((sw * bh) / sh).max(1) as u32, bh as u32)
    }
}

/// Decodes up to `max` frames of a GIF, each scaled to fit `w` x `h`, into 32-bit DIBs.
fn decode_gif(
    bytes: &[u8],
    w: u32,
    h: u32,
    max: u32,
) -> windows::core::Result<(Vec<HBITMAP>, (i32, i32))> {
    unsafe {
        // The wizard thread may already be in an apartment; either way WIC works.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = factory.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        let count = decoder.GetFrameCount()?.min(max);
        let mut out = Vec::new();
        let mut size = (0, 0);
        for i in 0..count {
            let frame = decoder.GetFrame(i)?;
            let (mut fw, mut fh) = (0u32, 0u32);
            frame.GetSize(&mut fw, &mut fh)?;
            let (tw, th) = fit((fw, fh), (w, h));
            let conv = factory.CreateFormatConverter()?;
            conv.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGR,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&conv, tw, th, WICBitmapInterpolationModeFant)?;
            let stride = tw * 4;
            let mut px = vec![0u8; (stride * th) as usize];
            scaler.CopyPixels(std::ptr::null(), stride, &mut px)?;
            if let Some(b) = dib_from(&px, tw as i32, th as i32) {
                out.push(b);
                size = (tw as i32, th as i32);
            }
        }
        Ok((out, size))
    }
}

fn dib_from(px: &[u8], w: i32, h: i32) -> Option<HBITMAP> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bmp = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        let _ = unsafe { DeleteObject(HGDIOBJ(bmp.0)) };
        return None;
    }
    unsafe { std::ptr::copy_nonoverlapping(px.as_ptr(), bits.cast::<u8>(), px.len()) };
    Some(bmp)
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn fit_keeps_aspect_inside_the_box() {
        assert_eq!((200, 112), fit((1280, 720), (200, 140)));
        assert_eq!((100, 140), fit((500, 700), (200, 140)));
        assert_eq!((200, 140), fit((200, 140), (200, 140)));
    }
}
