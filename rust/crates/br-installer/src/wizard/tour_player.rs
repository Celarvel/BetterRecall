// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Feature tour player for the Progress page: the slide's title, text and counter, and its GIF
//! (decoded with WIC, scaled to the picture box) for the Fluent Setup window to draw.

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, HBITMAP,
    HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGR, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};

use br_contracts::Edition;

use crate::wizard::tour::{TOUR_DIR, TOUR_JSON, TourDeck, TourSlide, TourState, parse_tour};

const MAX_FRAMES: u32 = 120;

pub struct TourPlayer {
    deck: TourDeck,
    pub state: TourState,
    exe: std::path::PathBuf,
    frames: Vec<HBITMAP>,
    frame_size: (i32, i32),
    box_size: (u32, u32),
    pub visible: bool,
}

impl TourPlayer {
    pub fn load(exe: &Path, edition: Edition, still: bool) -> Option<Self> {
        let json = crate::payload::read_payload_entry(exe, TOUR_JSON).ok()??;
        let deck = parse_tour(&String::from_utf8(json).ok()?).ok()?.for_edition(edition);
        let state = TourState::new(deck.slides.len(), deck.slide_ms, still);
        Some(Self {
            deck,
            state,
            exe: exe.to_path_buf(),
            frames: Vec::new(),
            frame_size: (0, 0),
            box_size: (1, 1),
            visible: false,
        })
    }

    #[cfg(test)]
    pub fn for_test() -> Self {
        let mut deck = parse_tour(include_str!("../../../../../assets/tour/tour.json")).expect("tour");
        deck.slides.retain(|s| s.image.is_some());
        let state = TourState::new(deck.slides.len(), deck.slide_ms, true);
        Self {
            deck,
            state,
            exe: std::path::PathBuf::new(),
            frames: Vec::new(),
            frame_size: (0, 0),
            box_size: (1, 1),
            visible: true,
        }
    }

    pub fn start(&mut self, box_size: (u32, u32)) {
        self.visible = true;
        self.box_size = (box_size.0.max(1), box_size.1.max(1));
        self.load_slide();
    }

    pub fn stop(&mut self) {
        self.visible = false;
        self.free_frames();
    }

    pub fn resize(&mut self, box_size: (u32, u32)) {
        let box_size = (box_size.0.max(1), box_size.1.max(1));
        if self.visible && box_size != self.box_size {
            self.box_size = box_size;
            let frame = self.state.frame;
            self.load_slide();
            self.state.frame = frame.min(self.frames.len().saturating_sub(1));
        }
    }

    pub fn on_timer(&mut self) -> bool {
        if !self.visible {
            return false;
        }
        let t = self.state.tick(crate::wizard::tour::FRAME_MS);
        if t.slide {
            self.load_slide();
        }
        t.slide || t.frame
    }

    pub fn slide(&self) -> &TourSlide {
        &self.deck.slides[self.state.index.min(self.deck.slides.len().saturating_sub(1))]
    }

    pub fn counter(&self) -> String {
        self.state.counter()
    }

    pub fn frame(&self) -> Option<(HBITMAP, i32, i32)> {
        let bmp = self
            .frames
            .get(self.state.frame.min(self.frames.len().saturating_sub(1)))?;
        Some((*bmp, self.frame_size.0, self.frame_size.1))
    }

    fn load_slide(&mut self) {
        let image = self.slide().image.clone();
        self.free_frames();
        let (w, h) = self.box_size;
        let max = if self.state.still { 1 } else { MAX_FRAMES };
        if let Some(image) = image
            && let Ok(Some(bytes)) = crate::payload::read_payload_entry(&self.exe, &format!("{TOUR_DIR}/{image}"))
            && let Ok((frames, size)) = decode_gif(&bytes, w, h, max)
        {
            self.frames = frames;
            self.frame_size = size;
        }
        self.state.frames = self.frames.len().max(1);
    }

    fn free_frames(&mut self) {
        for b in self.frames.drain(..) {
            // SAFETY: Each drained HBITMAP is owned by self.frames and not selected into any DC.
            let _ = unsafe { DeleteObject(HGDIOBJ(b.0)) };
        }
    }
}

impl Drop for TourPlayer {
    fn drop(&mut self) {
        self.free_frames();
    }
}

pub fn fit(src: (u32, u32), box_: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (src.0.max(1) as u64, src.1.max(1) as u64);
    let (bw, bh) = (box_.0.max(1) as u64, box_.1.max(1) as u64);
    if sw * bh > sh * bw {
        (bw as u32, ((sh * bw) / sw).max(1) as u32)
    } else {
        (((sw * bh) / sh).max(1) as u32, bh as u32)
    }
}

fn decode_gif(
    bytes: &[u8],
    w: u32,
    h: u32,
    max: u32,
) -> windows::core::Result<(Vec<HBITMAP>, (i32, i32))> {
    // SAFETY: Runs on the STA UI thread; bytes outlives the WIC stream and px has size stride * th.
    unsafe {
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
    // SAFETY: info has valid BITMAPINFOHEADER size/dimensions and &mut bits receives the pixel buffer.
    let bmp = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        // SAFETY: bmp is an owned HBITMAP from CreateDIBSection not selected into any DC.
        let _ = unsafe { DeleteObject(HGDIOBJ(bmp.0)) };
        return None;
    }
    // SAFETY: bits is non-null GDI memory of w * h * 4 bytes (== px.len()), disjoint from px.
    unsafe { std::ptr::copy_nonoverlapping(px.as_ptr(), bits.cast::<u8>(), px.len()) };
    Some(bmp)
}
