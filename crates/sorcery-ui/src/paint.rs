use egui::{
    Color32, TextureId, TexturesDelta,
    epaint::{ClippedPrimitive, ImageData, Primitive, Vertex},
};
use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct Painter(HashMap<TextureId, Texture>);

struct Texture {
    width: usize,
    pixels: Vec<Color32>,
}

impl Painter {
    pub fn update(&mut self, delta: &TexturesDelta) {
        for (id, patch) in &delta.set {
            let width = patch.image.width();
            let pixels = match &patch.image {
                ImageData::Color(c) => c.pixels.clone(),
                ImageData::Font(f) => f.srgba_pixels(None).collect(),
            };
            if let Some([x, y]) = patch.pos {
                let tex = self.0.get_mut(id).expect("partial update before texture");
                for (line, src) in pixels.chunks_exact(width).enumerate() {
                    let start = (y + line) * tex.width + x;
                    tex.pixels[start..start + width].copy_from_slice(src);
                }
            } else {
                self.0.insert(*id, Texture { width, pixels });
            }
        }
    }

    pub fn free(&mut self, delta: TexturesDelta) {
        for id in delta.free {
            self.0.remove(&id);
        }
    }

    pub fn draw(&self, out: &mut [u32], width: usize, scale: f32, jobs: &[ClippedPrimitive]) {
        out.fill(0x0b0c10);
        for job in jobs {
            let Primitive::Mesh(mesh) = &job.primitive else {
                continue;
            };
            let Some(tex) = self.0.get(&mesh.texture_id) else {
                continue;
            };
            let r = job.clip_rect;
            let clip = [
                (r.left() * scale).round() as usize,
                (r.top() * scale).round() as usize,
                ((r.right() * scale).round() as usize).min(width),
                ((r.bottom() * scale).round() as usize).min(out.len() / width),
            ];
            for ids in mesh.indices.chunks_exact(3) {
                let vertices = [ids[0], ids[1], ids[2]].map(|i| mesh.vertices[i as usize]);
                tex.triangle(out, width, scale, clip, vertices);
            }
        }
    }
}

// Pixel centres, half-open spans: adjacent triangles share an edge exactly once.
fn first(x: f32) -> usize {
    (x - 0.5).ceil() as usize
}

fn rgb(c: Color32) -> u32 {
    u32::from_be_bytes([0, c.r(), c.g(), c.b()])
}

fn blend(dst: &mut u32, src: Color32) {
    let inv = 255 - u32::from(src.a());
    let [_, r, g, b] = dst.to_be_bytes();
    let fade = |v: u8| ((u32::from(v) * inv + 127) / 255) as u8;
    *dst = rgb(src) + u32::from_be_bytes([0, fade(r), fade(g), fade(b)]);
}

impl Texture {
    fn triangle(
        &self,
        out: &mut [u32],
        width: usize,
        scale: f32,
        clip: [usize; 4],
        mut v: [Vertex; 3],
    ) {
        for p in &mut v {
            p.pos = p.pos * scale;
        }
        v.sort_unstable_by(|a, b| a.pos.y.total_cmp(&b.pos.y));
        let [a, b, c] = v;
        let ab = b.pos - a.pos;
        let ac = c.pos - a.pos;
        let det = ab.x * ac.y - ab.y * ac.x;
        if det.abs() < 1e-6 {
            return;
        }
        let inv = det.recip();
        let solid = v.iter().all(|p| p.uv == egui::epaint::WHITE_UV);
        let flat = a.color == b.color && b.color == c.color;
        let edge = |p: Vertex, q: Vertex, y: f32| {
            p.pos.x + (q.pos.x - p.pos.x) * ((y - p.pos.y) / (q.pos.y - p.pos.y))
        };
        for row in first(a.pos.y).max(clip[1])..first(c.pos.y).min(clip[3]) {
            let y = row as f32 + 0.5;
            let x0 = edge(a, c, y);
            let x1 = if y < b.pos.y {
                edge(a, b, y)
            } else {
                edge(b, c, y)
            };
            let left = first(x0.min(x1)).max(clip[0]);
            let right = first(x0.max(x1)).min(clip[2]);
            if left >= right {
                continue;
            }
            let start = row * width;
            let span = &mut out[start + left..start + right];
            if solid && flat && a.color.a() == 255 {
                span.fill(rgb(a.color));
                continue;
            }
            for (i, dst) in span.iter_mut().enumerate() {
                let dx = (left + i) as f32 + 0.5 - a.pos.x;
                let dy = y - a.pos.y;
                let u = (dx * ac.y - dy * ac.x) * inv;
                let w = (dy * ab.x - dx * ab.y) * inv;
                let mut color = a.color;
                if !flat {
                    let [r, g, blue, alpha] = [0, 1, 2, 3].map(|j| {
                        (f32::from(a.color[j]) * (1. - u - w)
                            + f32::from(b.color[j]) * u
                            + f32::from(c.color[j]) * w
                            + 0.5) as u8
                    });
                    color = Color32::from_rgba_premultiplied(r, g, blue, alpha);
                }
                if !solid {
                    let uv = a.uv + (b.uv - a.uv) * u + (c.uv - a.uv) * w;
                    let height = self.pixels.len() / self.width;
                    let x = ((uv.x * self.width as f32) as usize).min(self.width - 1);
                    let y = ((uv.y * height as f32) as usize).min(height - 1);
                    let texel = self.pixels[y * self.width + x];
                    if texel == Color32::TRANSPARENT {
                        continue;
                    }
                    let [r, g, blue, alpha] = [0, 1, 2, 3]
                        .map(|j| ((u16::from(color[j]) * u16::from(texel[j]) + 127) / 255) as u8);
                    color = Color32::from_rgba_premultiplied(r, g, blue, alpha);
                }
                blend(dst, color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{
        ColorImage, Rect, TextureOptions,
        epaint::{ImageDelta, Mesh},
        pos2,
    };

    #[test]
    fn clipped_scaled_quad_blends_once_across_diagonal() {
        let mut painter = Painter::default();
        let id = TextureId::Managed(1);
        let image = ColorImage::new([2, 1], Color32::WHITE);
        let red = ColorImage::new([1, 1], Color32::from_rgba_premultiplied(128, 0, 0, 128));
        let delta = TexturesDelta {
            set: vec![
                (id, ImageDelta::full(image, TextureOptions::NEAREST)),
                (
                    id,
                    ImageDelta::partial([1, 0], red, TextureOptions::NEAREST),
                ),
            ],
            free: vec![id],
        };
        painter.update(&delta);
        let mut mesh = Mesh::with_texture(id);
        mesh.add_rect_with_uv(
            Rect::from_min_max(pos2(0., 0.), pos2(2., 2.)),
            Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
            Color32::WHITE,
        );
        let mut out = [0; 16];
        painter.draw(
            &mut out,
            4,
            2.,
            &[ClippedPrimitive {
                clip_rect: Rect::from_min_max(pos2(0.5, 0.), pos2(2., 2.)),
                primitive: Primitive::Mesh(mesh),
            }],
        );
        for row in out.chunks_exact(4) {
            assert_eq!(row, &[0x0b0c10, 0xffffff, 0x850608, 0x850608]);
        }
        painter.free(delta);
        assert!(painter.0.is_empty());
    }
}
