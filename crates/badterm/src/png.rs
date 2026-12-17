//! Screenshots and `--render` as PNG files: 8-bit RGB, compressed by the
//! `png` crate (which reads the bezels' pictures too). A screen of text is
//! tens of KB, as other programs write it.

/// Encode 0RGB pixels (`width` x `height`) as a PNG file.
pub fn encode(pixels: &[u32], width: usize, height: usize) -> Vec<u8> {
    assert_eq!(pixels.len(), width * height);
    let rgb: Vec<u8> = pixels.iter().flat_map(|&px| [(px >> 16) as u8, (px >> 8) as u8, px as u8]).collect();
    let mut out = Vec::new();
    let mut png = png::Encoder::new(&mut out, width as u32, height as u32);
    png.set_color(png::ColorType::Rgb);
    png.set_depth(png::BitDepth::Eight);
    png.set_compression(png::Compression::Balanced);
    // Into memory, of a size the picture has: nothing here can fail.
    let mut writer = png.write_header().expect("a PNG header in memory");
    writer.write_image_data(&rgb).expect("a PNG's pixels in memory");
    writer.finish().expect("a PNG in memory");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_structure() {
        let png = encode(&[0xFF0000, 0x00FF00, 0x0000FF, 0xFFFFFF], 2, 2);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x02\0\0\0\x02\x08\x02"));
        assert!(png.ends_with(b"IEND\xae\x42\x60\x82"));
        // It reads back as the same pixels.
        let decoder = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut buf).unwrap();
        assert_eq!(buf, [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
    }

    /// A screen of text is tens of KB, as other programs write it, not the
    /// 770 KB of its pixels stored as they are.
    #[test]
    fn a_screen_is_small() {
        let (w, h) = (640, 400);
        // Text-like: rows of glyph-sized dots on black, in a few colors.
        let pixels: Vec<u32> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let lit = (x / 8 + y / 16) % 3 != 0 && (x % 8 + y % 16) % 5 < 2;
                if lit { [0xAAAAAA, 0x55FFFF, 0xFFFF55][(y / 16) % 3] } else { 0 }
            })
            .collect();
        let png = encode(&pixels, w, h);
        assert!(png.len() < 100_000, "{} bytes", png.len());
        let mut reader = png::Decoder::new(std::io::Cursor::new(&png)).read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..3], &[0, 0, 0]);
        assert_eq!(buf.len(), w * h * 3);
    }
}
