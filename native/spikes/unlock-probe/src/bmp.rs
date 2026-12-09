//! Snapshots: the agent's last captured frame written as a 32-bit BMP, so what
//! capture saw (and what typing did on the lock screen) can be looked at
//! afterwards. A copy of each new frame is kept on the GPU ([`LastFrame`]);
//! a snapshot reads that copy back, so it works on a still screen, where Desktop
//! Duplication delivers no new frame.
//!
//! ## References
//! - ID3D11DeviceContext::CopyResource (same size and format):
//!   <https://learn.microsoft.com/en-us/windows/win32/api/d3d11/nf-d3d11-id3d11devicecontext-copyresource>
//! - Staging resources and Map with D3D11_MAP_READ:
//!   <https://learn.microsoft.com/en-us/windows/win32/api/d3d11/nf-d3d11-id3d11devicecontext-map>
//! - BMP layout (BITMAPFILEHEADER, BITMAPINFOHEADER; a negative height is a
//!   top-down bitmap): <https://learn.microsoft.com/en-us/windows/win32/api/wingdi/ns-wingdi-bitmapinfoheader>

use std::io::Write;
use std::path::Path;

use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

/// Snapshots wider than this are scaled down by a whole factor.
const MAX_WIDTH: u32 = 1920;

/// A GPU copy of the newest frame.
pub struct LastFrame {
    texture: ID3D11Texture2D,
    desc: D3D11_TEXTURE2D_DESC,
}

impl LastFrame {
    /// Copy `frame` into the kept texture, (re)creating it when the size or
    /// format changed.
    pub fn update(
        slot: &mut Option<LastFrame>,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        frame: &ID3D11Texture2D,
    ) -> Result<(), String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: a live texture; out param initialised.
        unsafe { frame.GetDesc(&mut desc) };
        let same = slot.as_ref().is_some_and(|l| {
            l.desc.Width == desc.Width
                && l.desc.Height == desc.Height
                && l.desc.Format == desc.Format
        });
        if !same {
            let mine = D3D11_TEXTURE2D_DESC {
                MipLevels: 1,
                ArraySize: 1,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: 0,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                ..desc
            };
            let mut tex = None;
            // SAFETY: a complete description; out param initialised.
            unsafe { device.CreateTexture2D(&mine, None, Some(&mut tex)) }
                .map_err(|e| format!("CreateTexture2D: {e}"))?;
            let texture = tex.ok_or("CreateTexture2D returned nothing")?;
            *slot = Some(LastFrame {
                texture,
                desc: mine,
            });
        }
        if let Some(l) = slot.as_ref() {
            // SAFETY: same size and format, both on `device`.
            unsafe { context.CopyResource(&l.texture, frame) };
        }
        Ok(())
    }

    /// Write the kept frame to `path` as a BMP. Returns the saved size.
    pub fn save(
        &self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        path: &Path,
    ) -> Result<(u32, u32), String> {
        if self.desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(format!("frame format {:?} is not BGRA8", self.desc.Format));
        }
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..self.desc
        };
        let mut staging = None;
        // SAFETY: a complete description; out param initialised.
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
            .map_err(|e| format!("CreateTexture2D(staging): {e}"))?;
        let staging = staging.ok_or("CreateTexture2D(staging) returned nothing")?;
        // SAFETY: same size and format.
        unsafe { context.CopyResource(&staging, &self.texture) };

        let (w, h) = (self.desc.Width, self.desc.Height);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: a staging texture with CPU read access; unmapped below.
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .map_err(|e| format!("Map: {e}"))?;
        // Every `step`th pixel of every `step`th row: a 4K screen is saved at
        // 1920 wide, which keeps a run's folder small enough to send and still
        // shows whether a dot appeared in the password box.
        let step = w.div_ceil(MAX_WIDTH).max(1) as usize;
        let (out_w, out_h) = ((w as usize).div_ceil(step), (h as usize).div_ceil(step));
        let row = w as usize * 4;
        let mut pixels = Vec::with_capacity(out_w * out_h * 4);
        for y in (0..h as usize).step_by(step) {
            // SAFETY: Map gives `RowPitch` bytes per row for `h` rows; each row
            // holds at least `w` BGRA pixels.
            let src = unsafe {
                std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
                    row,
                )
            };
            for px in src.as_chunks::<4>().0.iter().step_by(step) {
                pixels.extend_from_slice(px);
            }
        }
        // SAFETY: mapped above.
        unsafe { context.Unmap(&staging, 0) };
        let (out_w, out_h) = (out_w as u32, out_h as u32);
        write_bmp(path, out_w, out_h, &pixels).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok((out_w, out_h))
    }
}

fn write_bmp(path: &Path, w: u32, h: u32, bgra: &[u8]) -> std::io::Result<()> {
    let data_len = bgra.len() as u32;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    // BITMAPFILEHEADER (14 bytes)
    f.write_all(b"BM")?;
    f.write_all(&(14 + 40 + data_len).to_le_bytes())?;
    f.write_all(&0u32.to_le_bytes())?;
    f.write_all(&(14u32 + 40).to_le_bytes())?;
    // BITMAPINFOHEADER (40 bytes); negative height = top-down rows.
    f.write_all(&40u32.to_le_bytes())?;
    f.write_all(&(w as i32).to_le_bytes())?;
    f.write_all(&(-(h as i32)).to_le_bytes())?;
    f.write_all(&1u16.to_le_bytes())?;
    f.write_all(&32u16.to_le_bytes())?;
    f.write_all(&0u32.to_le_bytes())?; // BI_RGB
    f.write_all(&data_len.to_le_bytes())?;
    f.write_all(&2835i32.to_le_bytes())?;
    f.write_all(&2835i32.to_le_bytes())?;
    f.write_all(&0u32.to_le_bytes())?;
    f.write_all(&0u32.to_le_bytes())?;
    f.write_all(bgra)?;
    f.flush()
}
