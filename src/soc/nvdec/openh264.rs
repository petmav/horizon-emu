//! H.264 decoding by Cisco's OpenH264 (the `openh264` crate, built from
//! its bundled source), the host decoder where there is no VideoToolbox.
//! H.264 decoding is exact (ITU-T H.264 specifies the output samples),
//! so a stream it takes gives the pictures any other decoder gives.
//!
//! # What it takes
//!
//! I and P slices of the High profile NVDEC's sequence parameter sets name
//! (and Baseline). A picture with a B slice is refused: OpenH264 2.x does
//! not decode them exactly \[observed: x264 High streams, 320x192 and
//! 1280x720, against ffmpeg's decoder: I and P pictures equal bit for bit,
//! B pictures off by a few levels in places, with deblocking, temporal
//! direct mode or weighted prediction\], and a nearly right picture is not
//! the picture. Error concealment is off (the crate's default), so a
//! picture with data or references missing fails rather than being
//! patched. Interlaced coding, chroma beyond 4:2:0 and depths above 8 bits
//! are not in OpenH264 (the first two are refused before they get here).
//!
//! # One picture in, that picture out
//!
//! OpenH264 returns the pictures of profiles other than Baseline in display
//! order, from a queue it holds them in (`welsDecoderExt.cpp`
//! `ReorderPicturesInDisplay`); NVDEC writes the picture it was given to
//! that picture's surface. It takes `profile_idc` 66 and 83 (Scalable
//! Baseline) as Baseline and queues nothing, and it parses the sequence
//! parameter set of 83 as it parses High's (`au_parser.cpp` `ParseSps`),
//! so the decoder's copy of a High set is labelled 83. Without B slices
//! decoding order is display order anyway.

use openh264::{
    OpenH264API,
    decoder::{Decoder, DecoderConfig, Flush},
    formats::YUVSource,
};

use super::{Frame, h264};

/// `profile_idc` of the Baseline, High and Scalable Baseline profiles.
const BASELINE: u8 = 66;
const HIGH: u8 = 100;
const SCALABLE_BASELINE: u8 = 83;

/// A decoder that has been given one stream's parameter sets.
pub struct Session {
    decoder: Decoder,
}

/// The Annex B start code.
const START_CODE: [u8; 4] = [0, 0, 0, 1];

fn error(what: &str, error: openh264::Error) -> String {
    format!("OpenH264: {what}: {error}")
}

/// A sample's NAL units, each after its length (4 bytes, big-endian), as
/// a byte stream with a start code where each length was.
fn byte_stream(sample: &[u8]) -> Result<Vec<u8>, String> {
    let mut stream = sample.to_vec();
    let mut at = 0;
    while at < stream.len() {
        let length = stream
            .get(at..at + 4)
            .map(|bytes| u32::from_be_bytes(bytes.try_into().expect("4 bytes")) as usize)
            .filter(|&length| length <= stream.len() - at - 4)
            .ok_or("OpenH264: a sample's NAL unit lengths do not add up")?;
        stream[at..at + 4].copy_from_slice(&START_CODE);
        at += 4 + length;
    }
    Ok(stream)
}

impl Session {
    /// A session for the stream of `sps` and the picture parameter sets
    /// `pps` (NAL units with their header byte, no start code).
    pub fn new(sps: &[u8], pps: &[&[u8]]) -> Result<Session, String> {
        let mut sps = sps.to_vec();
        match sps.get_mut(1) {
            Some(profile) if *profile == HIGH => *profile = SCALABLE_BASELINE,
            Some(&mut BASELINE) => {}
            other => return Err(format!("OpenH264: profile {other:?} is not taken")),
        }
        let config = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
        let mut decoder = Decoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| error("no decoder", e))?;
        for set in std::iter::once(sps.as_slice()).chain(pps.iter().copied()) {
            let mut unit = START_CODE.to_vec();
            unit.extend_from_slice(set);
            if decoder
                .decode(&unit)
                .map_err(|e| error("parameter sets refused", e))?
                .is_some()
            {
                return Err("OpenH264: a picture from a parameter set".into());
            }
        }
        Ok(Session { decoder })
    }

    /// Decodes one picture: its slice NAL units, each prefixed with its
    /// length (4 bytes, big-endian).
    pub fn decode(&mut self, sample: &[u8]) -> Result<Frame, String> {
        let stream = byte_stream(sample)?;
        if h264::slices(&stream)?.into_iter().any(h264::is_b_slice) {
            return Err("OpenH264: B slices are not decoded exactly on this host".into());
        }
        self.decoder
            .decode(&stream)
            .map_err(|e| error("decoding failed", e))?
            .map(|picture| copy_planes(&picture))
            .ok_or_else(|| "OpenH264: no picture for the sample".into())
    }
}

/// The picture's planes, Cb and Cr interleaved.
fn copy_planes(picture: &impl YUVSource) -> Frame {
    let (width, height) = picture.dimensions();
    let (luma_stride, cb_stride, cr_stride) = picture.strides();
    let mut luma = Vec::with_capacity(width * height);
    for row in picture.y().chunks(luma_stride).take(height) {
        luma.extend_from_slice(&row[..width]);
    }
    let mut chroma = Vec::with_capacity(width * (height / 2));
    let rows = picture
        .u()
        .chunks(cb_stride)
        .zip(picture.v().chunks(cr_stride));
    for (cb, cr) in rows.take(height / 2) {
        for (&b, &r) in cb[..width / 2].iter().zip(&cr[..width / 2]) {
            chroma.extend([b, r]);
        }
    }
    Frame {
        width: width as u32,
        height: height as u32,
        luma,
        chroma,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 48×32 High profile streams of three pictures (testsrc2 with noise,
    /// encoded by x264, CABAC and 8×8 transform): I P P, and I P B in
    /// decoding order. `p-slices.i420` is FFmpeg's decode of the first.
    const P_STREAM: &[u8] = include_bytes!("testdata/p-slices.h264");
    const P_PICTURES: &[u8] = include_bytes!("testdata/p-slices.i420");
    const B_STREAM: &[u8] = include_bytes!("testdata/b-slices.h264");

    /// A session for `stream`'s parameter sets, and each of its slices as
    /// the sample NVDEC's session gets.
    fn open(stream: &[u8]) -> (Session, Vec<Vec<u8>>) {
        let starts: Vec<usize> = (0..stream.len())
            .filter(|&at| stream[at..].starts_with(&[0, 0, 0, 1]))
            .collect();
        let ends = starts.iter().skip(1).copied().chain([stream.len()]);
        let units: Vec<&[u8]> = starts
            .iter()
            .zip(ends)
            .map(|(&start, end)| &stream[start + 4..end])
            .collect();
        let session = Session::new(units[0], &units[1..2]).unwrap();
        let samples = units[2..]
            .iter()
            .map(|slice| [&(slice.len() as u32).to_be_bytes(), *slice].concat())
            .collect();
        (session, samples)
    }

    #[test]
    fn i_and_p_pictures_come_out_one_per_sample_and_exact() {
        let (mut session, samples) = open(P_STREAM);
        assert_eq!(samples.len(), 3);
        for (sample, picture) in samples.iter().zip(P_PICTURES.chunks(48 * 32 * 3 / 2)) {
            let frame = session.decode(sample).unwrap();
            let (luma, chroma) = picture.split_at(48 * 32);
            let (cb, cr) = chroma.split_at(chroma.len() / 2);
            let chroma: Vec<u8> = cb.iter().zip(cr).flat_map(|(&u, &v)| [u, v]).collect();
            assert_eq!((frame.width, frame.height), (48, 32));
            assert_eq!(frame.luma, luma);
            assert_eq!(frame.chroma, chroma);
        }
    }

    #[test]
    fn a_b_picture_is_refused() {
        let (mut session, samples) = open(B_STREAM);
        session.decode(&samples[0]).unwrap();
        session.decode(&samples[1]).unwrap();
        let error = session.decode(&samples[2]).err().unwrap();
        assert!(error.contains("B slices"), "{error}");
    }
}
