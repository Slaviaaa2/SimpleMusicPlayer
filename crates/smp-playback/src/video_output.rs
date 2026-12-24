//! Receives decoded pictures from LibVLC, which otherwise opens a window of
//! its own or needs a native handle that Wayland has no equivalent for.

use std::ffi::{c_char, c_uint, c_void};
use std::sync::Mutex;

use vlc::MediaPlayer;

const BYTES_PER_PIXEL: usize = 4;
/// What LibVLC recommends for its vectorized converters.
const ALIGNMENT: usize = 32;
/// Larger pictures are scaled down before they are copied around.
const MAX_WIDTH: u32 = 1920;
const MAX_HEIGHT: u32 = 1080;

/// One RGBA picture. Rows are `stride` bytes apart.
pub struct VideoFrame<'a> {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub pixels: &'a [u8],
}

pub(crate) struct VideoOutput {
    player: *mut vlc_sys::libvlc_media_player_t,
    picture: Mutex<Picture>,
    on_frame: Box<dyn Fn(VideoFrame) + Send + Sync>,
}

#[derive(Default)]
struct Picture {
    width: u32,
    height: u32,
    stride: usize,
    memory: Vec<AlignedBlock>,
}

#[derive(Clone, Copy)]
#[repr(C, align(32))]
struct AlignedBlock([u8; ALIGNMENT]);

impl VideoOutput {
    /// `on_frame` runs on a LibVLC thread. The result must outlive the
    /// player, which keeps a pointer to it.
    pub fn attach(player: &MediaPlayer, on_frame: impl Fn(VideoFrame) + Send + Sync + 'static) -> Box<Self> {
        let output = Box::new(Self {
            player: player.raw(),
            picture: Mutex::default(),
            on_frame: Box::new(on_frame),
        });
        let opaque = std::ptr::from_ref(&*output).cast_mut().cast::<c_void>();
        unsafe {
            vlc_sys::libvlc_video_set_callbacks(player.raw(), Some(lock), None, Some(display), opaque);
            vlc_sys::libvlc_video_set_format_callbacks(player.raw(), Some(set_up), None);
        }
        output
    }
}

/// Decides the format of the pictures to come. LibVLC scales to whatever size
/// is set here; the one it proposes includes the codec's padding.
unsafe extern "C" fn set_up(
    opaque: *mut *mut c_void,
    chroma: *mut c_char,
    width: *mut c_uint,
    height: *mut c_uint,
    pitches: *mut c_uint,
    lines: *mut c_uint,
) -> c_uint {
    unsafe {
        let output = &*(*opaque).cast::<VideoOutput>();
        let (mut real_width, mut real_height) = (0, 0);
        let is_known = vlc_sys::libvlc_video_get_size(output.player, 0, &mut real_width, &mut real_height) == 0
            && real_width > 0
            && real_height > 0;
        (*width, *height) = if is_known {
            fit_within_limits(real_width, real_height)
        } else {
            fit_within_limits(*width, *height)
        };

        let stride = (*width as usize * BYTES_PER_PIXEL).next_multiple_of(ALIGNMENT);
        let size = stride * *height as usize;
        *output.picture.lock().unwrap() = Picture {
            width: *width,
            height: *height,
            stride,
            memory: vec![AlignedBlock([0; ALIGNMENT]); size / ALIGNMENT],
        };

        std::ptr::copy_nonoverlapping(c"RGBA".as_ptr(), chroma, 4);
        *pitches = stride as c_uint;
        *lines = *height;
    }
    1
}

/// LibVLC calls `lock` and `display` in turn from a single thread, so the
/// memory handed out here is not read until it has been filled.
unsafe extern "C" fn lock(opaque: *mut c_void, planes: *mut *mut c_void) -> *mut c_void {
    unsafe {
        let output = &*opaque.cast::<VideoOutput>();
        *planes = output.picture.lock().unwrap().memory.as_mut_ptr().cast();
    }
    std::ptr::null_mut()
}

unsafe extern "C" fn display(opaque: *mut c_void, _picture: *mut c_void) {
    let output = unsafe { &*opaque.cast::<VideoOutput>() };
    let picture = output.picture.lock().unwrap();
    let pixels =
        unsafe { std::slice::from_raw_parts(picture.memory.as_ptr().cast::<u8>(), picture.memory.len() * ALIGNMENT) };
    (output.on_frame)(VideoFrame {
        width: picture.width,
        height: picture.height,
        stride: picture.stride,
        pixels,
    });
}

fn fit_within_limits(width: u32, height: u32) -> (u32, u32) {
    let scale = (f64::from(MAX_WIDTH) / f64::from(width))
        .min(f64::from(MAX_HEIGHT) / f64::from(height))
        .min(1.0);
    let scaled = |length: u32| ((f64::from(length) * scale).round() as u32).max(1);
    (scaled(width), scaled(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_pictures_shrink_and_keep_their_shape() {
        assert_eq!(fit_within_limits(1280, 720), (1280, 720));
        assert_eq!(fit_within_limits(3840, 2160), (1920, 1080));
        assert_eq!(fit_within_limits(1080, 1920), (608, 1080));
        assert_eq!(fit_within_limits(3840, 1600), (1920, 800));
    }
}
