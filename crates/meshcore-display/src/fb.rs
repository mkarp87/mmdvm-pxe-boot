//! The Linux framebuffer console, and switching its text console off.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;

const FBIOGET_VSCREENINFO: u32 = 0x4600;
const FBIOGET_FSCREENINFO: u32 = 0x4602;
const KDSETMODE: u32 = 0x4B3A;
const KD_TEXT: libc::c_ulong = 0;
const KD_GRAPHICS: libc::c_ulong = 1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Bitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

/// `struct fb_var_screeninfo` from linux/fb.h.
#[repr(C)]
#[derive(Default)]
struct VarInfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    transp: Bitfield,
    rest: [u32; 20],
}

/// `struct fb_fix_screeninfo` from linux/fb.h.
#[repr(C)]
struct FixInfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    kind: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

#[derive(Clone, Copy)]
struct Format {
    bytes: usize,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
}

impl Format {
    fn pixel(&self, rgb: &[u8]) -> u32 {
        let part = |v: u8, f: Bitfield| (u32::from(v) >> 8u32.saturating_sub(f.length)) << f.offset;
        part(rgb[0], self.red) | part(rgb[1], self.green) | part(rgb[2], self.blue)
    }
}

pub struct Screen {
    file: File,
    console: Option<File>,
    pub width: usize,
    pub height: usize,
    stride: usize,
    offset: usize,
    format: Format,
}

fn ioctl_read<T>(file: &File, request: u32, out: &mut T) -> io::Result<()> {
    // SAFETY: `out` is the struct the kernel fills for this request.
    let r = unsafe { libc::ioctl(file.as_raw_fd(), request as _, out as *mut T) };
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn set_console(console: &File, mode: libc::c_ulong) {
    // SAFETY: KDSETMODE takes its argument by value.
    unsafe {
        libc::ioctl(console.as_raw_fd(), KDSETMODE as _, mode);
    }
}

impl Screen {
    pub fn open(device: &str, console: &str) -> io::Result<Screen> {
        let file = OpenOptions::new().read(true).write(true).open(device)?;
        let mut var = VarInfo::default();
        ioctl_read(&file, FBIOGET_VSCREENINFO, &mut var)?;
        // SAFETY: all fields are integers, for which zero is valid.
        let mut fix: FixInfo = unsafe { std::mem::zeroed() };
        ioctl_read(&file, FBIOGET_FSCREENINFO, &mut fix)?;
        if !matches!(var.bits_per_pixel, 16 | 24 | 32) {
            return Err(io::Error::other(format!(
                "unsupported screen depth of {} bits",
                var.bits_per_pixel
            )));
        }
        let bytes = var.bits_per_pixel as usize / 8;
        let console = OpenOptions::new().read(true).write(true).open(console).ok();
        Ok(Screen {
            file,
            console,
            width: var.xres as usize,
            height: var.yres as usize,
            stride: fix.line_length as usize,
            offset: var.yoffset as usize * fix.line_length as usize + var.xoffset as usize * bytes,
            format: Format {
                bytes,
                red: var.red,
                green: var.green,
                blue: var.blue,
            },
        })
    }

    /// Stops the text console drawing over the picture. Repeated before every
    /// frame, since a login prompt restarting may switch it back.
    pub fn show(&self, rgb: &[u8]) -> io::Result<()> {
        if let Some(c) = &self.console {
            set_console(c, KD_GRAPHICS);
        }
        let f = self.format;
        let mut line = vec![0u8; self.width * f.bytes];
        for (y, row) in rgb.chunks_exact(self.width * 3).enumerate() {
            for (out, pixel) in line.chunks_exact_mut(f.bytes).zip(row.as_chunks::<3>().0) {
                out.copy_from_slice(&f.pixel(pixel).to_le_bytes()[..f.bytes]);
            }
            self.file
                .write_all_at(&line, (self.offset + y * self.stride) as u64)?;
        }
        Ok(())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if let Some(c) = &self.console {
            set_console(c, KD_TEXT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_formats() {
        let field = |offset, length| Bitfield {
            offset,
            length,
            msb_right: 0,
        };
        let rgb565 = Format {
            bytes: 2,
            red: field(11, 5),
            green: field(5, 6),
            blue: field(0, 5),
        };
        assert_eq!(rgb565.pixel(&[255, 255, 255]), 0xFFFF);
        assert_eq!(rgb565.pixel(&[255, 0, 0]), 0xF800);
        let xrgb = Format {
            bytes: 4,
            red: field(16, 8),
            green: field(8, 8),
            blue: field(0, 8),
        };
        assert_eq!(xrgb.pixel(&[1, 2, 3]), 0x010203);
        // The kernel structs have the sizes linux/fb.h gives on 64-bit.
        assert_eq!(std::mem::size_of::<VarInfo>(), 160);
        assert_eq!(std::mem::size_of::<FixInfo>(), 80);
    }
}
