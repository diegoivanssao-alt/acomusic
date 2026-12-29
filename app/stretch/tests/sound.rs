//! What comes out for sounds that are easy to measure. How it does on real music is in docs/LOGBOOK.md.

use acomusic_stretch::{Frame, Stretch, Tune};
use std::f64::consts::TAU;

const RATE: f64 = 44100.0;

fn tune(semitones: i32, speed: f64) -> Tune { Tune { pitch: 2f64.powf(f64::from(semitones) / 12.0), speed } }

/// Plays `secs` of `music`, a function of the time in seconds. `tunes` says how, by the time in the music.
fn play(secs: f64, music: impl Fn(f64) -> f64, tunes: impl Fn(f64) -> Tune) -> Vec<Frame> {
    // Worked out once, because the stretcher reads each moment many times.
    let whole: Vec<f32> = (0..).map(|i| f64::from(i) / RATE).take_while(|t| *t < secs).map(|t| music(t) as f32).collect();
    let mut stretch = Stretch::new(RATE as f32);
    stretch.seek(0.0);
    let (mut out, mut at) = (vec![], 0.0);
    while at < secs * RATE {
        at = stretch.next(tunes(at / RATE), &mut |from, to| for (i, f) in (from..).zip(to) {
            *f = [usize::try_from(i).ok().and_then(|i| whole.get(i)).copied().unwrap_or(0.0); 2];
        }, &mut out);
    }
    out
}

fn loud(sound: &[Frame]) -> f64 { (sound.iter().map(|f| f64::from(f[0]).powi(2)).sum::<f64>() / sound.len() as f64).sqrt() }

/// How much of `hz` is in there, as the height of its wave.
fn part(sound: &[Frame], hz: f64) -> f64 {
    let n = sound.len() as f64;
    let (re, im) = sound.iter().enumerate().fold((0.0, 0.0), |(re, im), (i, f)| {
        let bell = 1.0 - (TAU * i as f64 / n).cos();
        let (s, c) = (TAU * hz * i as f64 / RATE).sin_cos();
        (re + f64::from(f[0]) * bell * c, im + f64::from(f[0]) * bell * s)
    });
    2.0 * re.hypot(im) / n
}

/// A chord with one note in each range of frequencies and one on each seam between them.
const CHORD: [f64; 5] = [110.0, 400.0, 1000.0, 2500.0, 5000.0];
fn chord(t: f64) -> f64 { CHORD.iter().map(|hz| 0.15 * (TAU * hz * t).sin()).sum() }

#[test]
fn pitch_and_speed_change_each_on_their_own() {
    for (semitones, speed) in [(-7, 1.0), (7, 1.0), (0, 0.5), (0, 2.0), (-7, 2.0), (7, 0.5), (3, 1.25)] {
        let tune = tune(semitones, speed);
        let sound = play(3.0, chord, |_| tune);
        assert!((sound.len() as f64 / RATE - 3.0 / speed).abs() < 0.01, "{tune:?} lasts {}", sound.len() as f64 / RATE);
        let middle = &sound[sound.len() / 4..sound.len() * 3 / 4];
        for hz in CHORD {
            let (there, off) = (part(middle, hz * tune.pitch), part(middle, hz * tune.pitch * 1.1));
            assert!(there > 0.07 && there > 20.0 * off, "{hz} Hz with {tune:?}: {there}, beside it {off}");
        }
    }
}

#[test]
fn the_character_of_a_voice_stays() {
    // Overtones of 150 Hz that are loudest around 900 Hz.
    let voice = |t: f64| (1..40).map(|k| {
        let hz = 150.0 * f64::from(k);
        0.1 * (-((hz - 900.0) / 350.0).powi(2)).exp() * (TAU * hz * t).sin()
    }).sum::<f64>();
    for semitones in [-7, -3, 3, 7] {
        let tune = tune(semitones, 1.0);
        let sound = play(2.0, voice, |_| tune);
        let middle = &sound[30_000..60_000];
        let parts: Vec<(f64, f64)> = (1..40).map(|k| 150.0 * f64::from(k) * tune.pitch).map(|hz| (hz, part(middle, hz).powi(2))).collect();
        let centre = parts.iter().map(|(hz, p)| hz * p).sum::<f64>() / parts.iter().map(|(_, p)| p).sum::<f64>();
        assert!((centre - 900.0).abs() < 0.4 * (900.0 * tune.pitch - 900.0).abs(), "{semitones}: around {centre} Hz, and moved along it would be {}", 900.0 * tune.pitch);
    }
}

#[test]
fn a_drum_hit_stays_short_and_in_time() {
    let drum = |t: f64| { let s = t - 0.7; if s < 0.0 { 0.0 } else { 0.8 * (-s * 200.0).exp() * ((s * 9000.0).sin() + (s * 21_000.0).cos()) / 2.0 } };
    for (semitones, speed) in [(0, 0.5), (5, 1.0), (-5, 1.5)] {
        let sound = play(1.5, drum, |_| tune(semitones, speed));
        let at = (0.7 / speed * RATE) as usize;
        let hit = loud(&sound[at - 220..at + 1100]).powi(2) * 1320.0;
        let all = loud(&sound).powi(2) * sound.len() as f64;
        assert!(hit / all > 0.9, "{semitones} {speed}: only {} of it is where it belongs", hit / all);
    }
}

#[test]
fn normal_settings_leave_the_music_alone() {
    let sound = play(2.0, chord, |_| tune(0, 1.0));
    // The limiter looks 64 samples ahead, and one sample less comes out.
    let off = (0..200).map(|shift| {
        let apart: Vec<Frame> = (20_000..60_000).map(|i| [sound[i][0] - chord((i as f64 - f64::from(shift) + 100.0) / RATE) as f32; 2]).collect();
        loud(&apart)
    }).fold(f64::MAX, f64::min);
    assert!(off < 0.01 * loud(&sound), "{off}");
}

#[test]
fn no_change_clicks_and_nothing_is_too_loud() {
    let low = |t: f64| 0.9 * (TAU * 100.0 * t).sin();
    let sound = play(3.0, low, |t| tune((t * 20.0) as i32 % 15 - 7, 0.5 + t / 2.0));
    let step = sound.windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0, f32::max);
    assert!(step < 0.04, "a click of {step}");
    let full = |t: f64| (1..30).map(|k| (TAU * 90.0 * f64::from(k) * t).sin()).sum::<f64>().clamp(-1.0, 1.0);
    for semitones in [-7, 7] {
        let peak = play(1.0, full, |_| tune(semitones, 1.1)).iter().fold(0.0f32, |a, f| a.max(f[0].abs()));
        assert!((0.5..1.0).contains(&peak), "{peak}");
    }
}

#[test]
fn every_rate_plays_higher_and_lower() {
    for rate in [8000.0, 48000.0, 88200.0, 96000.0, 176_400.0, 192_000.0] {
        for semitones in [-7, 7] {
            let (mut stretch, mut out, mut at, tune) = (Stretch::new(rate), vec![], 0.0, tune(semitones, 1.0));
            stretch.seek(0.0);
            while at < f64::from(rate) { at = stretch.next(tune, &mut |from, to| for (i, f) in (from..).zip(to) { *f = [(i as f32 / rate * 440.0 * 6.2832).sin() * 0.5; 2] }, &mut out); }
            assert!(loud(&out[out.len() / 2..]) > 0.2, "{rate} with {semitones}: {}", loud(&out[out.len() / 2..]));
        }
    }
}

#[test]
fn plain_music_comes_out_to_the_sample_and_again_after_a_change() {
    let sound = play(3.0, chord, |t| if (1.0..1.5).contains(&t) { tune(4, 1.0) } else { tune(0, 1.0) });
    // The sound is held back by the limiter's look ahead.
    let off = |i: usize| (f64::from(sound[i][0]) - chord((i as f64) / RATE)).abs();
    assert!((100..40_000).all(|i| off(i) < 1e-4), "changed before the change");
    // Changing the pitch may move the rest by a few samples, not more, and nothing of the change stays.
    let tail = &sound[90_000..130_000];
    let moved = (-64i32..=64).map(|by| tail.iter().enumerate().map(|(i, f)| (f64::from(f[0]) - chord(f64::from(90_000 + i as i32 + by) / RATE)).abs()).fold(0.0, f64::max)).fold(9.0, f64::min);
    assert!(moved < 1e-3, "{moved} is left of the change");
}

#[test]
fn going_to_and_from_plain_music_is_smooth() {
    // Back and forth, also before a blend is over.
    for every in [0.01, 0.05, 0.3] {
        for other in [tune(5, 1.0), tune(-5, 1.0), tune(0, 1.03), tune(0, 2.0), tune(0, 0.5)] {
            let sound = play(3.0, |t| 0.5 * (TAU * 220.0 * t).sin(), |t| if (t / every) as u64 % 2 == 0 { tune(0, 1.0) } else { other });
            let step = sound.windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0, f32::max);
            assert!(step < 0.04, "a click of {step} with {other:?} every {every}");
        }
    }
}
