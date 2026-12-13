//! Observe only the authenticated display selected by the session.
use super::display::Display;
use base64::{Engine, engine::general_purpose::STANDARD};
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ConnectionExt, ImageFormat, ImageOrder},
    rust_connection::RustConnection,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const WIDTH: u16 = 1280;
const HEIGHT: u16 = 800;

fn title(conn: &RustConnection, window: u32, property: u32) -> Option<String> {
    let reply = conn
        .get_property(false, window, property, AtomEnum::ANY, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    if reply.format != 8 {
        return None;
    }
    let bytes = reply.value.split(|b| *b == 0).next()?;
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    text.truncate(text.floor_char_boundary(4096));
    (!text.is_empty()).then_some(text)
}

impl Display {
    pub fn windows(&self) -> Result<Vec<String>> {
        let conn = &self.connection;
        let root = conn.setup().roots[0].root;
        let list = conn.intern_atom(false, b"_NET_CLIENT_LIST")?.reply()?.atom;
        let name = conn.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
        let clients = conn
            .get_property(false, root, list, AtomEnum::WINDOW, 0, 128)?
            .reply()?;
        let mut titles = Vec::new();
        // Even with six-byte JSON escapes the entire reply must fit 64 KiB.
        let mut budget = 10 * 1024;
        for window in clients.value32().into_iter().flatten() {
            // Clients can disappear between enumeration and the property lookup.
            if let Some(text) =
                title(conn, window, name).or_else(|| title(conn, window, AtomEnum::WM_NAME.into()))
                && text.len() <= budget
            {
                budget -= text.len();
                titles.push(text);
            }
        }
        Ok(titles)
    }

    fn pixels(&self) -> Result<Vec<u8>> {
        let setup = self.connection.setup();
        let image = self
            .connection
            .get_image(
                ImageFormat::Z_PIXMAP,
                setup.roots[0].root,
                0,
                0,
                WIDTH,
                HEIGHT,
                u32::MAX,
            )?
            .reply()?;
        if image.depth != 24 || image.data.len() != WIDTH as usize * HEIGHT as usize * 4 {
            return Err("unexpected X server pixel layout".into());
        }
        let mut pixels = image.data;
        if setup.image_byte_order == ImageOrder::MSB_FIRST {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.reverse()
            }
        }
        Ok(pixels)
    }

    pub fn screenshot(&self) -> Result<String> {
        let pixels = self.pixels()?;
        let rgb: Vec<_> = pixels
            .chunks_exact(4)
            .flat_map(|p| [p[2], p[1], p[0]])
            .collect();
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, WIDTH.into(), HEIGHT.into());
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_compression(png::Compression::Fastest);
        encoder.write_header()?.write_image_data(&rgb)?;
        Ok(STANDARD.encode(bytes))
    }

    pub fn frame(&self) -> Result<String> {
        jpeg(&self.pixels()?, WIDTH, HEIGHT, 1024 * 1024)
    }

    pub fn thumbnail(&self) -> Result<String> {
        let pixels = self.pixels()?;
        let stride = WIDTH as usize * 4;
        let mut small = Vec::with_capacity(pixels.len() / 16);
        // Average each 4x4 block so thin text survives downsampling.
        for rows in pixels.chunks_exact(stride * 4) {
            for x in (0..stride).step_by(16) {
                let mut sum = [0u16; 4];
                for row in rows.chunks_exact(stride) {
                    for pixel in row[x..x + 16].chunks_exact(4) {
                        for i in 0..3 {
                            sum[i] += u16::from(pixel[i]);
                        }
                    }
                }
                small.extend(sum.map(|v| (v / 16) as u8));
            }
        }
        jpeg(&small, WIDTH / 4, HEIGHT / 4, 45 * 1024)
    }
}

fn jpeg(pixels: &[u8], width: u16, height: u16, limit: usize) -> Result<String> {
    for quality in [80, 55, 30, 10] {
        let mut bytes = Vec::new();
        jpeg_encoder::Encoder::new(&mut bytes, quality).encode(
            pixels,
            width,
            height,
            jpeg_encoder::ColorType::Bgra,
        )?;
        if bytes.len() <= limit {
            return Ok(STANDARD.encode(bytes));
        }
    }
    Err("oversize JPEG".into())
}
