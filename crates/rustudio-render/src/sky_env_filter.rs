//! Studio's environment mip pyramid after SkyLinearFS or AdvSkyLinearEnvFS.
//! FastConvDownsamplePS builds the source pyramid. FastConvolutionPS
//! uses it for the first two filtered mips, then SpecularConvFS samples
//! the preceding filtered mip. Each pass stores R11G11B10 radiance.

use std::future::Future;
use std::task::{Context, Poll, Waker};

use glam::Vec3;

use super::{cube_face_dir, cube_face_st, env_probe_gpu::CONVOLUTION};

/// Stops a filter that runs in steps until it is polled again. It does so
/// after every row of texels.
pub(super) async fn pause() {
    let mut paused = false;
    std::future::poll_fn(|_| {
        if std::mem::replace(&mut paused, true) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// Runs a filter to its end.
pub(super) fn finish<T>(filter: impl Future<Output = T>) -> T {
    let mut filter = std::pin::pin!(filter);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(done) = filter.as_mut().poll(&mut cx) {
            return done;
        }
    }
}

/// A filter that runs in steps on the page's main thread. It has the
/// `try_recv` of the channel the desktop's thread uses.
#[cfg(target_arch = "wasm32")]
pub(super) struct Steps<T>(std::pin::Pin<Box<dyn Future<Output = T>>>);

#[cfg(target_arch = "wasm32")]
impl<T> Steps<T> {
    pub(super) fn new(filter: impl Future<Output = T> + 'static) -> Self {
        Self(Box::pin(filter))
    }

    /// Runs the filter for about `SKY_ENV_WEB_STEP_S`. Don't call it again
    /// after it returns the result.
    pub(super) fn try_recv(&mut self) -> Result<T, std::sync::mpsc::TryRecvError> {
        let started = rustudio_core::time::Instant::now();
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(done) = self.0.as_mut().poll(&mut cx) {
                return Ok(done);
            }
            if started.elapsed().as_secs_f32() >= rustudio_core::mech::SKY_ENV_WEB_STEP_S {
                return Err(std::sync::mpsc::TryRecvError::Empty);
            }
        }
    }
}

struct CubeLevel {
    width: usize,
    pixels: Vec<Vec3>,
}

impl CubeLevel {
    async fn render(
        width: usize,
        in_steps: bool,
        sample: impl Fn(usize, f32, f32) -> Vec3 + Sync,
    ) -> Self {
        let render_row = |face: usize, y: usize, pixels: &mut Vec<Vec3>| {
            for x in 0..width {
                let u = (x as f32 + 0.5) / width as f32;
                let v = (y as f32 + 0.5) / width as f32;
                pixels.push(r11g11b10(sample(face, u, v)));
            }
        };
        if in_steps {
            let mut pixels = Vec::with_capacity(6 * width * width);
            for face in 0..6 {
                for y in 0..width {
                    render_row(face, y, &mut pixels);
                    pause().await;
                }
            }
            return Self { width, pixels };
        }
        let render_face = |face: usize| {
            let mut pixels = Vec::with_capacity(width * width);
            for y in 0..width {
                render_row(face, y, &mut pixels);
            }
            pixels
        };
        #[cfg(not(target_arch = "wasm32"))]
        let pixels = std::thread::scope(|scope| {
            let faces: Vec<_> = (0..6)
                .map(|face| scope.spawn(move || render_face(face)))
                .collect();
            faces
                .into_iter()
                .flat_map(|face| face.join().unwrap())
                .collect()
        });
        #[cfg(target_arch = "wasm32")]
        let pixels = (0..6).flat_map(render_face).collect();
        Self { width, pixels }
    }

    fn at(&self, face: usize, x: i32, y: i32) -> Vec3 {
        let size = self.width as i32;
        if (0..size).contains(&x) && (0..size).contains(&y) {
            return self.pixels
                [face * self.width * self.width + y as usize * self.width + x as usize];
        }
        let width = size as f32;
        let ray = cube_face_dir(face, (x as f32 + 0.5) / width, (y as f32 + 0.5) / width);
        let (face, u, v) = cube_face_st(ray);
        let x = ((u * width) as usize).min(self.width - 1);
        let y = ((v * width) as usize).min(self.width - 1);
        self.pixels[face * self.width * self.width + y * self.width + x]
    }

    fn sample(&self, ray: Vec3) -> Vec3 {
        let (face, u, v) = cube_face_st(ray);
        let x = u * self.width as f32 - 0.5;
        let y = v * self.width as f32 - 0.5;
        let x0 = x.floor() as i32;
        let y0 = y.floor() as i32;
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;
        self.at(face, x0, y0)
            .lerp(self.at(face, x0 + 1, y0), fx)
            .lerp(
                self.at(face, x0, y0 + 1)
                    .lerp(self.at(face, x0 + 1, y0 + 1), fx),
                fy,
            )
    }

    async fn downsample(&self, in_steps: bool) -> Self {
        let width = (self.width / 2).max(1);
        // FastConvDownsamplePS offsets the NDC taps by ±0.75 / width.
        let offset = 0.375 / width as f32;
        Self::render(width, in_steps, |face, u, v| {
            let mut colors = Vec3::ZERO;
            let mut weighted = Vec3::ZERO;
            let mut total = 0.0;
            for (du, dv) in [
                (-offset, -offset),
                (offset, -offset),
                (-offset, offset),
                (offset, offset),
            ] {
                let (s, t) = (u + du, v + dv);
                let (x, y) = (2.0 * s - 1.0, 1.0 - 2.0 * t);
                let r2 = x * x + y * y + 1.0;
                let weight = r2 * r2.sqrt();
                let color = self.sample(cube_face_dir(face, s, t));
                colors += color;
                weighted += weight * color;
                total += weight;
            }
            colors * 0.125 + weighted * (0.5 / total)
        })
        .await
    }
}

// The GPU capture's floating-point render target truncates on each write.
// Subnormal values have a fixed step instead of an exponent-relative one.
fn r11g11b10(value: Vec3) -> Vec3 {
    let pack = |x: f32, bits: u32| {
        let x = x.clamp(0.0, if bits == 6 { 65024.0 } else { 64512.0 });
        if x < 2.0_f32.powi(-14) {
            let step = 2.0_f32.powi(-14 - bits as i32);
            (x / step).floor() * step
        } else {
            let mask = !((1 << (23 - bits)) - 1);
            f32::from_bits(x.to_bits() & mask)
        }
    };
    Vec3::new(pack(value.x, 6), pack(value.y, 6), pack(value.z, 5))
}

fn fast_convolution(source: &[CubeLevel], mip: usize, face: usize, u: f32, v: f32) -> Vec3 {
    let n = cube_face_dir(face, u, v);
    let a = n.abs() / n.abs().max_element();
    let base = (mip - 1) * 30;
    let mut color = Vec3::ZERO;
    let mut total = 0.0;
    for (i, axis) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
        let shift = i >> 1;
        let axis_weight = (a[(1 - (i & 1)) - shift].max(a[2 - shift]) - 0.75) * 4.0;
        if axis_weight <= 0.0 {
            continue;
        }
        let t = axis.cross(n).normalize();
        let b = n.cross(t);
        for k in 2 * i..2 * i + 2 {
            let [ct, cb, cn, lod, weight] =
                [0, 6, 12, 18, 24].map(|row| CONVOLUTION[base + row + k]);
            for tap in 0..4 {
                let d = ct[tap] * t + cb[tap] * b + cn[tap] * n;
                let d = d / d.abs().max_element();
                let lod = (lod[tap] + 0.75 * d.length_squared().log2())
                    .clamp(0.0, (source.len() - 1).min(5) as f32);
                let lo = lod.floor() as usize;
                let hi = (lo + 1).min(source.len() - 1);
                let c = source[lo].sample(d).lerp(source[hi].sample(d), lod.fract());
                let w = axis_weight * weight[tap];
                color += c * w;
                total += w;
            }
        }
    }
    (color / total).max(Vec3::ZERO)
}

async fn specular_convolution(previous: &CubeLevel, mip: usize, in_steps: bool) -> CubeLevel {
    let a2 = (mip as f32 / 5.0).powi(4);
    // SpecularConvFS's 32 Hammersley directions, expressed in its tangent frame.
    let taps: [(Vec3, f32); 32] = std::array::from_fn(|i| {
        let u = (i as u32).reverse_bits() as f32 / 4294967296.0;
        let phi = std::f32::consts::TAU * i as f32 / 32.0;
        let cos_theta = ((1.0 - u) / (1.0 + (a2 - 1.0) * u)).sqrt();
        let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
        let (sin_phi, cos_phi) = phi.sin_cos();
        let half = Vec3::new(sin_theta * cos_phi, sin_theta * sin_phi, cos_theta);
        let ray = 2.0 * cos_theta * half - Vec3::Z;
        (ray, ray.z.clamp(0.0, 1.0))
    });
    let total: f32 = taps.iter().map(|&(_, weight)| weight).sum();
    CubeLevel::render((previous.width / 2).max(1), in_steps, |face, u, v| {
        let n = cube_face_dir(face, u, v);
        let up = if n.z.abs() < 0.999 { Vec3::Z } else { Vec3::X };
        let t = up.cross(n).normalize();
        let b = n.cross(t);
        let mut color = Vec3::ZERO;
        for &(ray, weight) in &taps {
            if weight > 0.0 {
                color += previous.sample(t * ray.x + b * ray.y + n * ray.z) * weight;
            }
        }
        color / total
    })
    .await
}

/// Mips 1 and 2 use CB4's coefficients and the downsample pyramid.
/// Mips 3..5 use the previous filtered level and the mip's roughness.
/// `in_steps` pauses after each row and gives the same result.
pub(super) async fn filter(
    base: Vec<[f32; 3]>,
    width: u32,
    levels: usize,
    plain_base: Option<&[u8]>,
    in_steps: bool,
) -> Vec<(u32, Vec<u8>)> {
    let mut pixels = Vec::with_capacity(base.len());
    for row in base.chunks_exact(width as usize) {
        pixels.extend(row.iter().map(|&c| r11g11b10(Vec3::from_array(c))));
        if in_steps {
            pause().await;
        }
    }
    let mut source = vec![CubeLevel { width: width as usize, pixels }];
    for mip in 1..levels.min(6) {
        let next = source[mip - 1].downsample(in_steps).await;
        source.push(next);
    }
    let mut filtered = Vec::new();
    for mip in 1..levels {
        let level = if mip <= 2 {
            CubeLevel::render(source[mip].width, in_steps, |face, u, v| {
                fast_convolution(&source, mip, face, u, v)
            })
            .await
        } else {
            let previous = &filtered[mip - 2];
            if mip <= 5 {
                specular_convolution(previous, mip, in_steps).await
            } else {
                previous.downsample(in_steps).await
            }
        };
        filtered.push(level);
    }
    let mut mips = Vec::with_capacity(levels);
    for (mip, level) in std::iter::once(source.remove(0)).chain(filtered).enumerate() {
        if let (0, Some(raw)) = (mip, plain_base) {
            mips.push((width, raw.to_vec()));
            continue;
        }
        // env_sky_lod decodes plain sky as rgb² and Atmosphere as 4 × rgb².
        let scale = if plain_base.is_some() { 1.0 } else { 0.25 };
        let mut bytes = Vec::with_capacity(level.pixels.len() * 4);
        for row in level.pixels.chunks_exact(level.width) {
            for c in row {
                let [r, g, b] = c
                    .to_array()
                    .map(|v| ((v * scale).clamp(0.0, 1.0).sqrt() * 255.0).round() as u8);
                bytes.extend_from_slice(&[r, g, b, 255]);
            }
            if in_steps {
                pause().await;
            }
        }
        mips.push((level.width as u32, bytes));
    }
    mips
}
