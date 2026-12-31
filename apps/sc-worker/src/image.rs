use super::MIB;
use anyhow::{Context, Result, ensure};
use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use sc_ipc::ImageSource;
use sc_model::{JPEG_HEADER_LIMIT, Mime, image_size};
use std::{
    fs::File,
    io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};
use zune_jpeg::{
    JpegDecoder,
    zune_core::{colorspace::ColorSpace, options::DecoderOptions},
};

struct Pixels {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

fn admit(
    width: u32,
    height: u32,
    depth: u8,
    channels: usize,
    frames: u32,
    thumb: bool,
) -> Result<usize> {
    ensure!(
        width > 0
            && height > 0
            && width <= 65535
            && height <= 65535
            && matches!(depth, 1 | 2 | 4 | 8 | 16)
            && (1..=4).contains(&channels)
            && frames == 1,
        "invalid image geometry"
    );
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .context("pixel count")?;
    let rgba = pixels.checked_mul(4).context("RGBA size")?;
    let raw = pixels
        .checked_mul(channels)
        .and_then(|n| n.checked_mul(usize::from(depth.div_ceil(8))))
        .and_then(|n| n.checked_mul(frames as usize))
        .context("image size")?;
    let budget = if thumb { 48 } else { 128 };
    ensure!(
        raw.max(rgba) <= (budget - 8) * MIB,
        "image memory budget exceeded"
    );
    Ok(rgba)
}

fn png(file: BufReader<File>, thumb: bool) -> Result<Pixels> {
    let mut decoder = png::Decoder::new_with_limits(file, png::Limits { bytes: 4 * MIB });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    let size = admit(
        width,
        height,
        info.bit_depth as u8,
        info.color_type.samples(),
        info.animation_control.map_or(1, |a| a.num_frames),
        thumb,
    )?;
    let mut rgba = vec![0; size];
    let info = reader.next_frame(&mut rgba)?;
    ensure!(
        (info.width, info.height) == (width, height),
        "partial animation frame"
    );
    let channels = info.color_type.samples();
    if channels != 4 {
        // Expand backwards in the same allocation, including grayscale and alpha.
        for i in (0..size / 4).rev() {
            let s = i * channels;
            let pixel = match channels {
                1 => [rgba[s], rgba[s], rgba[s], 255],
                2 => [rgba[s], rgba[s], rgba[s], rgba[s + 1]],
                3 => [rgba[s], rgba[s + 1], rgba[s + 2], 255],
                _ => anyhow::bail!("unsupported PNG"),
            };
            rgba[i * 4..][..4].copy_from_slice(&pixel);
        }
    }
    Ok(Pixels {
        width,
        height,
        rgba,
    })
}

fn jpeg(file: BufReader<File>, thumb: bool) -> Result<Pixels> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .jpeg_set_max_metadata_size(MIB)
        .jpeg_set_max_scans(32);
    let mut decoder = JpegDecoder::new_with_options(file, options);
    decoder.decode_headers()?;
    let info = decoder.info().context("JPEG header")?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    let size = admit(width, height, 8, info.components.into(), 1, thumb)?;
    ensure!(
        info.multi_picture_information.is_none() && decoder.output_buffer_size() == Some(size),
        "unsupported JPEG"
    );
    Ok(Pixels {
        width,
        height,
        rgba: decoder.decode()?,
    })
}

fn bitmap(mut file: File, bmp: bool, thumb: bool) -> Result<Pixels> {
    let mut offset = 0;
    if bmp {
        let mut header = [0; 14];
        file.read_exact(&mut header)?;
        ensure!(&header[..2] == b"BM", "invalid bitmap");
        offset = u32::from_le_bytes(header[10..].try_into()?);
    }
    let mut header = [0; 40];
    file.read_exact(&mut header)?;
    let word = |p: usize| u32::from_le_bytes(header[p..p + 4].try_into().expect("fixed field"));
    let (len, width, h) = (word(0), word(4), word(8) as i32);
    let height = h.unsigned_abs();
    let depth = u16::from_le_bytes([header[14], header[15]]);
    ensure!(
        matches!(len, 40 | 108 | 124)
            && header[12..14] == [1, 0]
            && matches!(depth, 24 | 32)
            && word(16) == 0
            && word(32) == 0,
        "expected uncompressed RGB bitmap"
    );
    let channels = usize::from(depth / 8);
    let size = admit(width, height, 8, channels, 1, thumb)?;
    let start = if bmp {
        ensure!(offset >= 14 + len, "bitmap offset");
        offset
    } else {
        len
    };
    let stride = (width as usize * channels).next_multiple_of(4);
    ensure!(
        file.metadata()?.len() >= start as u64 + stride as u64 * height as u64,
        "truncated bitmap"
    );
    file.seek(SeekFrom::Start(start.into()))?;
    let mut row = vec![0; stride];
    let mut rgba = vec![0; size];
    for i in 0..height {
        file.read_exact(&mut row)?;
        let y = if h > 0 { height - 1 - i } else { i };
        let dest = &mut rgba[(y * width * 4) as usize..];
        for (src, dst) in row
            .chunks_exact(channels)
            .zip(dest.as_chunks_mut::<4>().0.iter_mut().take(width as usize))
        {
            dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
        }
    }
    Ok(Pixels {
        width,
        height,
        rgba,
    })
}

fn resize(input: Pixels) -> Result<Pixels> {
    let edge = input.width.max(input.height);
    if edge <= 320 {
        return Ok(input);
    }
    let width = (input.width * 320 / edge).max(1);
    let height = (input.height * 320 / edge).max(1);
    let src = ImageRef::new(input.width, input.height, &input.rgba, PixelType::U8x4)?;
    let mut dst = Image::new(width, height, PixelType::U8x4);
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
        .use_alpha(false);
    Resizer::new().resize(&src, &mut dst, Some(&options))?;
    Ok(Pixels {
        width,
        height,
        rgba: dst.into_vec(),
    })
}

pub fn convert(mut file: File, source: ImageSource, output: &Path, thumb: bool) -> Result<bool> {
    use ImageSource::*;
    let pixels = match source {
        Rgba { width, height } => {
            let size = admit(width, height, 8, 4, 1, thumb)?;
            ensure!(file.metadata()?.len() == size as u64, "wrong raw length");
            let mut rgba = vec![0; size];
            file.read_exact(&mut rgba)?;
            Pixels {
                width,
                height,
                rgba,
            }
        }
        Bmp | Dib => bitmap(file, source == Bmp, thumb)?,
        #[cfg(target_os = "macos")]
        Tiff => {
            use tiff::ColorType;
            use tiff::decoder::{Decoder, DecodingResult};
            let mut decoder = Decoder::new(BufReader::new(file))?;
            let (width, height) = decoder.dimensions()?;
            let len = admit(width, height, 8, 4, 1, thumb)?;
            let channels = match decoder.colortype()? {
                ColorType::RGB(8) => 3,
                ColorType::RGBA(8) => 4,
                _ => anyhow::bail!("unsupported TIFF pixels"),
            };
            let DecodingResult::U8(mut rgba) = decoder.read_image()? else {
                anyhow::bail!("invalid TIFF")
            };
            ensure!(rgba.len() == len / 4 * channels, "wrong TIFF length");
            if channels == 3 {
                rgba.resize(len, 255);
                for i in (0..len / 4).rev() {
                    rgba.copy_within(i * 3..i * 3 + 3, i * 4);
                    rgba[i * 4 + 3] = 255;
                }
            }
            Pixels {
                width,
                height,
                rgba,
            }
        }
        Png | Jpeg => {
            // Peek into the decoder's buffer without copying metadata or rewinding.
            let (mime, mut file) = if source == Png {
                (Mime::Png, BufReader::new(file))
            } else {
                (
                    Mime::Jpeg,
                    BufReader::with_capacity(JPEG_HEADER_LIMIT, file),
                )
            };
            let (w, h) =
                image_size(mime, file.fill_buf()?).context("invalid image header or dimensions")?;
            admit(w, h, 8, 4, 1, thumb)?;
            if source == Png {
                png(file, thumb)?
            } else {
                jpeg(file, thumb)?
            }
        }
    };
    let retire = pixels.rgba.len() > 64 * MIB;
    let pixels = if thumb { resize(pixels)? } else { pixels };
    let mut encoder = png::Encoder::new(
        BufWriter::new(File::create_new(output)?),
        pixels.width,
        pixels.height,
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer_with_size(64 * 1024)?;
    stream.write_all(&pixels.rgba)?;
    stream.finish()?;
    writer.finish()?;
    Ok(retire)
}
