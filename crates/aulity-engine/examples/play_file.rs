//! Plays an audio file through the canonical pipeline: decode -> resample -> mix -> limit.
//!
//! `cargo run --example play_file -- <path> [seconds] [gain]`

use std::{error::Error, path::Path, sync::Arc, thread, time::Duration};

use aulity_engine::{
    decode::{decode_file, to_canonical},
    format::{CHANNELS, SAMPLE_RATE},
    player::{Clip, Player},
};

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: play_file <path> [seconds] [gain]")?;
    let seconds: Option<usize> = std::env::args().nth(2).and_then(|v| v.parse().ok());
    let gain: f32 = std::env::args()
        .nth(3)
        .and_then(|v| v.parse().ok())
        .unwrap_or(1.0);

    let decoded = decode_file(Path::new(&path))?;
    println!(
        "decoded: {} Hz, {} ch, {} frames",
        decoded.sample_rate,
        decoded.channels,
        decoded.frames()
    );

    let mut canonical = to_canonical(&decoded)?;
    if let Some(seconds) = seconds {
        canonical
            .samples
            .truncate(seconds * SAMPLE_RATE as usize * CHANNELS);
    }

    let clip = Arc::new(Clip::new(canonical));
    println!("playing {} frames at gain {gain}", clip.frames());
    let player = Player::play(Arc::clone(&clip), gain)?;
    while !player.is_finished() {
        thread::sleep(Duration::from_millis(50));
    }
    println!("done");
    Ok(())
}
