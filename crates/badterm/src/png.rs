//! Screenshots as PNG files: 8-bit RGB, compressed as every PNG writer
//! does (a text screen comes to a few kilobytes).

/// Encode 0RGB pixels (`width` x `height`) as a PNG file.
pub fn encode(pixels: &[u32], width: usize, height: usize) -> Vec<u8> {
    assert_eq!(pixels.len(), width * height);
    let rgb: Vec<u8> = pixels.iter().flat_map(|&px| [(px >> 16) as u8, (px >> 8) as u8, px as u8]).collect();
    let mut out = Vec::new();
    let mut png = png::Encoder::new(&mut out, width as u32, height as u32);
    png.set_color(png::ColorType::Rgb);
    png.set_depth(png::BitDepth::Eight);
    png.set_compression(png::Compression::High);
    // Writing to memory fails only for a size PNG cannot hold.
    if let Err(e) = png.write_header().and_then(|mut w| w.write_image_data(&rgb)) {
        log::warn!("PNG of {width}x{height}: {e}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    #[test]
    fn png_structure() {
        let png = encode(&[0xFF0000, 0x00FF00, 0x0000FF, 0xFFFFFF], 2, 2);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x02\0\0\0\x02\x08\x02"));
        assert!(png.ends_with(b"IEND\xae\x42\x60\x82"));
        assert_eq!(decode(&png), (2, 2, vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]));
    }

    /// A screen of text is a few kilobytes, as from any PNG writer (it was
    /// stored uncompressed, 770 KB).
    #[test]
    fn a_screen_is_compressed() {
        let (w, h) = (640, 400);
        let pixels: Vec<u32> =
            (0..w * h).map(|i| if (i % w / 8 + i / w / 16) % 3 == 0 { 0xAAAAAA } else { 0 }).collect();
        let png = encode(&pixels, w, h);
        assert!(png.len() < 20_000, "{} bytes", png.len());
        let (.., rgb) = decode(&png);
        assert_eq!(rgb.len(), w * h * 3);
        assert!(rgb.chunks(3).zip(&pixels).all(|(c, &p)| c == [(p >> 16) as u8, (p >> 8) as u8, p as u8]));
    }
}
