//! Safe wrapper around the C compositor (`csrc/compositor.c`).

use std::os::raw::{c_char, c_int};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Item {
    pub xid: u32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub alpha: f32,
    pub radius: f32,
    pub border: f32,
    pub border_a: u32,
    pub border_b: u32,
    pub border_angle: f32,
    pub shadow_range: f32,
    pub shadow_power: f32,
    pub shadow_color: u32,
    pub shadow_dx: f32,
    pub shadow_dy: f32,
    pub dim: f32,
    pub blur: i32,
    pub hidden: i32,
    pub opaque: i32,
    pub clip_x: f32,
    pub clip_y: f32,
    pub clip_w: f32,
    pub clip_h: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Blur {
    pub passes: i32,
    pub size: f32,
    pub noise: f32,
    pub brightness: f32,
    pub contrast: f32,
    pub vibrancy: f32,
}

extern "C" {
    fn ekc_init(err: *mut c_char, errlen: c_int) -> c_int;
    fn ekc_shutdown();
    fn ekc_fd() -> c_int;
    fn ekc_dispatch() -> c_int;
    fn ekc_window_ready(xid: u32) -> c_int;
    fn ekc_window_argb(xid: u32) -> c_int;
    fn ekc_set_background(top: u32, bottom: u32);
    fn ekc_set_blur(blur: *const Blur);
    fn ekc_frame(items: *const Item, count: c_int) -> i64;
    fn ekc_suspend(on: c_int);
    fn ekc_suspended() -> c_int;
    fn ekc_vsync() -> c_int;
    fn ekc_damage_all();
    fn ekc_stats(frames: *mut std::os::raw::c_long, mean_area: *mut f64);
}

/// The running compositor. At most one exists (the C side is a singleton).
pub struct Compositor {
    _private: (),
}

impl Compositor {
    pub fn start() -> Result<Compositor, String> {
        let mut buf = vec![0 as c_char; 512];
        let rc = unsafe { ekc_init(buf.as_mut_ptr(), buf.len() as c_int) };
        if rc == 0 {
            Ok(Compositor { _private: () })
        } else {
            let bytes: Vec<u8> = buf.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
            unsafe { ekc_shutdown() };
            Err(String::from_utf8_lossy(&bytes).into_owned())
        }
    }

    pub fn fd(&self) -> i32 {
        unsafe { ekc_fd() }
    }
    pub fn dispatch(&self) -> bool {
        unsafe { ekc_dispatch() != 0 }
    }
    pub fn ready(&self, xid: u32) -> bool {
        unsafe { ekc_window_ready(xid) != 0 }
    }
    pub fn argb(&self, xid: u32) -> bool {
        unsafe { ekc_window_argb(xid) != 0 }
    }
    pub fn set_background(&self, top: u32, bottom: u32) {
        unsafe { ekc_set_background(top, bottom) }
    }
    pub fn set_blur(&self, blur: Blur) {
        unsafe { ekc_set_blur(&blur) }
    }
    /// Render one frame; returns the CPU time spent in microseconds.
    pub fn frame(&self, items: &[Item]) -> i64 {
        unsafe { ekc_frame(items.as_ptr(), items.len() as c_int) }
    }
    pub fn suspend(&self, on: bool) {
        unsafe { ekc_suspend(on as c_int) }
    }
    pub fn suspended(&self) -> bool {
        unsafe { ekc_suspended() != 0 }
    }
    pub fn vsync(&self) -> bool {
        unsafe { ekc_vsync() != 0 }
    }
    /// Repaint everything on the next frame.
    pub fn damage_all(&self) {
        unsafe { ekc_damage_all() }
    }
    /// (frames that reached the GPU, mean fraction of the screen redrawn)
    pub fn stats(&self) -> (i64, f64) {
        let mut frames: std::os::raw::c_long = 0;
        let mut area = 0.0;
        unsafe { ekc_stats(&mut frames, &mut area) };
        (frames as i64, area)
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        unsafe { ekc_shutdown() }
    }
}
