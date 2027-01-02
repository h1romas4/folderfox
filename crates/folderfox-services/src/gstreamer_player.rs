use super::{Cmd, Shared};
use gst::prelude::*;
use gstreamer as gst;
use std::sync::Arc;
use std::sync::atomic::Ordering;

struct Pipeline(gst::Pipeline);

impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

pub(super) fn run(path: &str, volume: f64, shared: &Arc<Shared>) -> Result<(), String> {
    run_with_sink(path, volume, shared, "autoaudiosink")
}

fn run_with_sink(
    path: &str,
    initial_volume: f64,
    shared: &Arc<Shared>,
    sink_name: &str,
) -> Result<(), String> {
    gst::init().map_err(|e| format!("GStreamer initialization: {e}"))?;
    let make = |name| {
        gst::ElementFactory::make(name)
            .build()
            .map_err(|e| format!("GStreamer {name}: {e}"))
    };
    let source = make("chipstreamsrc")?;
    source.set_property("location", path);
    let convert = make("audioconvert")?;
    let resample = make("audioresample")?;
    let volume = make("volume")?;
    volume.set_property("volume", initial_volume.clamp(0., 100.) / 100.);
    let sink = make(sink_name)?;
    sink.set_property("sync", true);
    let pipeline = Pipeline(gst::Pipeline::new());
    pipeline
        .0
        .add_many([&source, &convert, &resample, &volume, &sink])
        .map_err(|e| e.to_string())?;
    gst::Element::link_many([&source, &convert, &resample, &volume, &sink])
        .map_err(|e| e.to_string())?;
    let bus = pipeline.0.bus().ok_or("GStreamer pipeline has no bus")?;
    pipeline
        .0
        .set_state(gst::State::Paused)
        .map_err(|e| format!("GStreamer pause: {e}"))?;
    let mut paused = true;
    let mut muted = false;
    let mut ended = false;
    let mut current_volume = initial_volume.clamp(0., 100.);
    while !shared.stop.load(Ordering::Relaxed) {
        let commands =
            std::mem::take(&mut *shared.commands.lock().unwrap_or_else(|e| e.into_inner()));
        for cmd in commands {
            match cmd {
                Cmd::TogglePause => {
                    if paused && ended {
                        pipeline
                            .0
                            .seek_simple(gst::SeekFlags::FLUSH, gst::ClockTime::ZERO)
                            .map_err(|e| format!("GStreamer seek: {e}"))?;
                        ended = false;
                    }
                    paused = !paused;
                    pipeline
                        .0
                        .set_state(if paused {
                            gst::State::Paused
                        } else {
                            gst::State::Playing
                        })
                        .map_err(|e| format!("GStreamer playback: {e}"))?;
                }
                Cmd::Seek(secs) => {
                    if secs.is_finite() {
                        pipeline
                            .0
                            .seek_simple(
                                gst::SeekFlags::FLUSH,
                                gst::ClockTime::from_seconds_f64(secs.max(0.)),
                            )
                            .map_err(|e| format!("GStreamer seek: {e}"))?;
                        ended = false;
                    }
                }
                Cmd::Volume(value) => {
                    current_volume = value;
                    volume.set_property("volume", value / 100.);
                }
                Cmd::ToggleMute => {
                    muted = !muted;
                    volume.set_property("mute", muted);
                }
            }
        }
        if let Some(message) = bus.timed_pop(gst::ClockTime::from_mseconds(25)) {
            match message.view() {
                gst::MessageView::Error(e) => return Err(format!("GStreamer: {}", e.error())),
                gst::MessageView::Eos(..) => {
                    paused = true;
                    ended = true;
                    pipeline
                        .0
                        .set_state(gst::State::Paused)
                        .map_err(|e| format!("GStreamer pause: {e}"))?;
                }
                _ => {}
            }
        }
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = pipeline.0.query_position::<gst::ClockTime>() {
            state.pos = pos.seconds_f64();
        }
        if let Some(duration) = pipeline.0.query_duration::<gst::ClockTime>() {
            state.duration = duration.seconds_f64();
        }
        state.paused = paused;
        state.volume = current_volume;
        state.muted = muted;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for(shared: &Shared, predicate: impl Fn(super::super::State) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(error) = shared.error.lock().unwrap().as_ref() {
                panic!("{error}");
            }
            if predicate(*shared.state.lock().unwrap()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "timed out waiting for player: {:?}",
            *shared.state.lock().unwrap()
        );
    }

    #[test]
    #[ignore = "requires the chipstreamsrc GStreamer plugin"]
    fn chipstream_playback_controls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.vgm");
        let mut bytes = vec![0; 0x40];
        bytes[0..4].copy_from_slice(b"Vgm ");
        bytes[8..12].copy_from_slice(&0x150u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&3_579_545u32.to_le_bytes());
        bytes[0x18..0x1c].copy_from_slice(&88_200u32.to_le_bytes());
        bytes.extend_from_slice(&[0x61, 0x44, 0xac, 0x61, 0x44, 0xac, 0x66]);
        let size = (bytes.len() - 4) as u32;
        bytes[4..8].copy_from_slice(&size.to_le_bytes());
        std::fs::write(&path, bytes).unwrap();

        let shared = Arc::new(Shared::new(50.));
        let worker_shared = shared.clone();
        let worker = std::thread::spawn(move || {
            let result = run_with_sink(path.to_str().unwrap(), 50., &worker_shared, "fakesink");
            if let Err(error) = result {
                *worker_shared.error.lock().unwrap() = Some(error);
            }
        });
        wait_for(&shared, |s| s.duration > 1.9 && s.paused);
        shared.commands.lock().unwrap().push_back(Cmd::TogglePause);
        wait_for(&shared, |s| !s.paused && s.pos > 0.05);
        shared.commands.lock().unwrap().extend([
            Cmd::TogglePause,
            Cmd::Seek(1.),
            Cmd::Volume(25.),
            Cmd::ToggleMute,
        ]);
        wait_for(&shared, |s| {
            s.paused && s.pos >= 0.9 && s.volume == 25. && s.muted
        });
        shared.stop.store(true, Ordering::Relaxed);
        worker.join().unwrap();
        assert!(shared.error.lock().unwrap().is_none());
    }
}
