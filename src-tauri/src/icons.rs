//! Draws the tray icon at runtime: a little Mac mini with a status light.

use tauri::image::Image;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Light {
    Online,
    Offline,
    Unknown,
}

fn round_rect_sd(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hw - r);
    let qy = (py - cy).abs() - (hh - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

fn circle_sd(px: f32, py: f32, cx: f32, cy: f32, r: f32) -> f32 {
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r
}

fn cover(sd: f32) -> f32 {
    (0.5 - sd).clamp(0.0, 1.0)
}

pub fn tray(light: Light) -> Image<'static> {
    const S: u32 = 32;
    let dot = match light {
        Light::Online => [52u8, 199, 89],
        Light::Offline => [255, 69, 58],
        Light::Unknown => [142, 142, 147],
    };
    let mut rgba = vec![0u8; (S * S * 4) as usize];
    for y in 0..S {
        for x in 0..S {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            // Body of the Mac mini, seen from the front at a slight angle.
            let body = cover(round_rect_sd(px, py, 15.0, 15.0, 13.5, 8.0, 3.5));
            let slot = cover(round_rect_sd(px, py, 15.0, 17.5, 7.0, 0.9, 0.9)) * body;
            // A clear ring around the status light so it reads on any taskbar.
            let gap = cover(circle_sd(px, py, 24.5, 24.5, 7.5));
            let light_a = cover(circle_sd(px, py, 24.5, 24.5, 5.5));

            // The gap clears the body wherever the light is, so the two never overlap.
            let (c, a) = if light_a > 0.0 {
                (dot.map(|v| v as f32), light_a)
            } else {
                let mut c = [226.0f32, 229.0, 234.0];
                for (i, v) in c.iter_mut().enumerate() {
                    *v = *v * (1.0 - slot) + [120.0, 124.0, 132.0][i] * slot;
                }
                (c, body * (1.0 - gap))
            };
            let i = ((y * S + x) * 4) as usize;
            rgba[i] = c[0].round().clamp(0.0, 255.0) as u8;
            rgba[i + 1] = c[1].round().clamp(0.0, 255.0) as u8;
            rgba[i + 2] = c[2].round().clamp(0.0, 255.0) as u8;
            rgba[i + 3] = (a * 255.0).round() as u8;
        }
    }
    Image::new_owned(rgba, S, S)
}
