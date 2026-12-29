//! Changes the pitch and the speed of music, each without the other, and leaves the character of a voice alone.
//!
//! A phase vocoder: the music is cut into short overlapping frames, each frame is turned into its frequencies, and
//! the frames are laid down again closer together or further apart. That changes the length and not the pitch.
//! Reading the result faster or slower then changes the pitch, and the length back. What makes it sound good:
//!
//! - **Three frame lengths.** Low notes need long frames to stay steady, drum hits need short ones to stay sharp.
//! - **Phases spread from the loudest frequencies outwards** ("Phase vocoder done right", Průša and Holighaus, 2017), so
//!   everything that belongs to one hit or one note stays lined up.
//! - **The envelope goes back to where it was.** A voice is known by which frequency ranges are loud. After a
//!   transposition each range gets the loudness it had before, so a singer sings higher and doesn't shrink.

mod fft;

use fft::Fft;
use std::{collections::VecDeque, f32::consts::PI};

/// One moment of sound, left and right.
pub type Frame = [f32; 2];

/// Output samples, before the pitch changes, between two looks at the settings. This and the lengths below are for the usual
/// rates. `Stretch::by` makes them last as long at higher ones.
const TICK: usize = 128;
/// Frame length and range in Hz of each band. A frame starts every quarter of its length.
const BANDS: [(usize, f32, f32); 3] = [(4096, 0.0, 400.0), (2048, 400.0, 2500.0), (512, 2500.0, 30000.0)];
const LONGEST: usize = BANDS[0].0;
/// Ticks between a frame's start and the middle of a long one, which is when its sound is heard.
const AHEAD: usize = LONGEST / 2 / TICK;
/// How far a frequency range fades into the next, in Hz.
const FADE: f32 = 150.0;
/// Samples in which the music as it was made fades into the changed one, or back. About 23 ms.
const BLEND: usize = 1024;
/// Which band the envelope is taken from.
const VOICE: usize = 1;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Tune {
    /// How many times higher.
    pub pitch: f64,
    /// How many times faster.
    pub speed: f64,
}

impl Tune {
    /// Nothing to change.
    fn is_plain(self) -> bool { self.pitch == 1.0 && self.speed == 1.0 }
}

pub struct Stretch {
    rate: f32,
    /// How many times more samples there are than at a usual rate: 1, 2 or 4.
    by: usize,
    bands: Vec<Band>,
    voice: Voice,
    /// Where in the music the next frames are centred, in samples. While only plain music is heard there are no frames, and
    /// this is where the sound is.
    at: f64,
    /// How much of the sound is the music as it was made, which costs next to nothing. 1 is all of it.
    plain: f32,
    /// Where that is in the music during a blend.
    beside: f64,
    /// Nothing was heard since the last jump, so there is nothing to blend with.
    begins: bool,
    music: Vec<Frame>,
    changed: Vec<Frame>,
    /// The same for the frames before, oldest first. The first one's middle is where the sound is.
    path: VecDeque<f64>,
    ticks: usize,
    /// Sound with frames still to be added, starting with the oldest.
    sum: VecDeque<Frame>,
    reader: Reader,
    limit: Limit,
}

impl Stretch {
    pub fn new(rate: f32) -> Stretch {
        let by = (rate as usize / 44100).max(1).next_power_of_two();
        let bands = BANDS.iter().map(|&(n, low, high)| Band::new(n * by, low, high, rate)).collect();
        Stretch { rate, by, bands, voice: Voice::new(BANDS[VOICE].0 * by, rate), at: 0.0, plain: 0.0, beside: 0.0, begins: true, music: vec![], changed: vec![], path: VecDeque::new(), ticks: 0, sum: VecDeque::new(), reader: Reader::default(), limit: Limit::default() }
    }

    pub fn rate(&self) -> f32 { self.rate }

    /// Starts over at sample `at` of the music.
    pub fn seek(&mut self, at: f64) {
        self.at = at;
        self.begins = true;
        self.limit = Limit::default();
        self.forget();
    }

    /// Drops all frames.
    fn forget(&mut self) {
        self.ticks = 0;
        self.path.clear();
        self.sum.clear();
        self.reader = Reader::default();
        for b in &mut self.bands { b.fresh = true }
    }

    /// The most samples it reads at once.
    pub fn longest(&self) -> usize { LONGEST * self.by }

    /// Everything from here on may still be read or heard.
    pub fn back(&self) -> f64 {
        // The first frames after plain music begin half a frame before the sound.
        if self.path.is_empty() { return self.at - (self.longest() * 5 / 4) as f64 }
        self.path.front().map_or(self.at, |at| at.min(self.at)).min(self.at - (self.longest() * 3 / 4) as f64)
    }

    /// Nothing from here on was read yet.
    pub fn front(&self) -> f64 { self.at + (self.longest() / 2) as f64 }

    /// The music that is read from now on is the same, `by` samples further along.
    pub fn renumber(&mut self, by: f64) {
        self.at += by;
        self.beside += by;
        for at in &mut self.path { *at += by }
    }

    /// Adds some more sound to `out`. `read` fills a buffer with the music from a sample on, with silence outside of it.
    /// Returns where in the music the new sound ends.
    pub fn next(&mut self, tune: Tune, read: &mut dyn FnMut(i64, &mut [Frame]), out: &mut Vec<Frame>) -> f64 {
        let tick = TICK * self.by;
        let goal = if tune.is_plain() { 1.0 } else { 0.0 };
        if std::mem::take(&mut self.begins) { self.plain = goal }
        if self.path.is_empty() && self.plain == 1.0 {
            if tune.is_plain() {
                self.music.resize(tick, [0.0; 2]);
                read(self.at.round() as i64, &mut self.music);
                self.at += tick as f64;
                let limit = &mut self.limit;
                out.extend(self.music.iter().filter_map(|frame| limit.pass(*frame)));
                return self.at;
            }
            self.beside = self.at;
        }
        if self.path.is_empty() {
            // The first sound needs frames from before it.
            self.at -= (AHEAD * tick) as f64 * tune.speed / tune.pitch;
            for _ in 0..AHEAD * 2 {
                self.tick(tune, read);
                self.sum.drain(..tick);
            }
        }
        self.tick(tune, read);
        self.reader.push(self.sum.drain(..tick));
        self.changed.clear();
        let changed = &mut self.changed;
        self.reader.read(tune.pitch, |frame| changed.push(frame));
        if self.plain != goal { self.blend(goal, read) }
        let limit = &mut self.limit;
        out.extend(self.changed.iter().filter_map(|frame| limit.pass(*frame)));
        if self.plain == 1.0 {
            self.forget();
            self.at = self.beside;
            return self.at;
        }
        self.path[0]
    }

    /// Mixes plain music into `changed`, each moment a bit more or a bit less.
    fn blend(&mut self, goal: f32, read: &mut dyn FnMut(i64, &mut [Frame])) {
        let len = self.changed.len();
        if self.plain == 0.0 { self.beside = self.path[0] - len as f64 }
        self.music.resize(len, [0.0; 2]);
        read(self.beside.round() as i64, &mut self.music);
        self.beside += len as f64;
        let step = 1.0 / (BLEND * self.by) as f32;
        for (to, plain) in self.changed.iter_mut().zip(&self.music) {
            self.plain += (goal - self.plain).clamp(-step, step);
            for c in 0..2 { to[c] += (plain[c] - to[c]) * self.plain }
        }
    }

    /// Adds the frames that are due. No later one touches the first tick of `sum`.
    fn tick(&mut self, tune: Tune, read: &mut dyn FnMut(i64, &mut [Frame])) {
        let (tick, longest) = (TICK * self.by, self.longest());
        self.sum.resize(longest + tick, [0.0; 2]);
        let voice = tune.pitch != 1.0;
        // The voice band goes first, for the envelope that all of them use.
        for i in [VOICE, 0, 2] {
            let (mut b, n) = (&mut self.bands[i], BANDS[i].0 * self.by);
            if self.ticks % (n / 4 / tick) != 0 { continue }
            b.look(self.at, read);
            if i == VOICE && voice { self.voice.listen(b, tune.pitch as f32) }
            let longer = (tune.pitch / tune.speed) as f32;
            if i == VOICE { b.turn(longer, None) } else {
                let voice_due = self.ticks % (BANDS[VOICE].0 / 4 / TICK) == 0;
                let [low, voice, high] = &mut self.bands[..] else { unreachable!() };
                b = if i == 0 { low } else { high };
                b.turn(longer, voice_due.then_some(voice));
            }
            let gain = voice.then_some(&self.voice);
            b.add(gain, self.sum.range_mut((longest - n) / 2..(longest + n) / 2));
        }
        self.path.push_back(self.at);
        if self.path.len() > AHEAD { self.path.pop_front(); }
        self.ticks += 1;
        self.at += tick as f64 * tune.speed / tune.pitch;
    }
}

/// Frequencies of one frame, left and right.
struct Spectrum { re: [Vec<f32>; 2], im: [Vec<f32>; 2] }

impl Spectrum {
    fn new(bins: usize) -> Spectrum {
        let two = || [vec![0.0; bins], vec![0.0; bins]];
        Spectrum { re: two(), im: two() }
    }

    /// Bin `i` here against bin `j` of `other`: its angle says how far one is turned from the other.
    fn against(&self, i: usize, other: &Spectrum, j: usize) -> (f32, f32) {
        let mut sum = (0.0, 0.0);
        for c in 0..2 {
            let (ar, ai, br, bi) = (self.re[c][i], self.im[c][i], other.re[c][j], other.im[c][j]);
            sum.0 += ar * br + ai * bi;
            sum.1 += ai * br - ar * bi;
        }
        sum
    }
}

/// One of the three frame lengths, and the range of frequencies it is good for.
struct Band {
    n: usize,
    /// Bins with sound in them, and how much of each is this band's.
    bins: std::ops::Range<usize>,
    share: Vec<f32>,
    window: Vec<f32>,
    fft: Fft,
    /// The frame being laid down, the one laid down before, and the one a quarter length before this in the music.
    now: Spectrum,
    last: Spectrum,
    back: Spectrum,
    /// How far each bin is turned on its way out, now and in the frame before.
    turned: Vec<f32>,
    before: Vec<f32>,
    loud: Vec<f32>,
    loud_before: Vec<f32>,
    /// Louder than a neighbour: who tells whom. Kept between frames to save the memory.
    heap: std::collections::BinaryHeap<Known>,
    done: Vec<bool>,
    music: Vec<Frame>,
    wave: Vec<f32>,
    fresh: bool,
}

/// A bin whose turn is known, loudest first. `past` is one of the frame before.
#[derive(PartialEq)]
struct Known { loud: f32, bin: usize, past: bool }
impl Eq for Known {}
impl PartialOrd for Known { fn partial_cmp(&self, other: &Known) -> Option<std::cmp::Ordering> { Some(self.cmp(other)) } }
impl Ord for Known { fn cmp(&self, other: &Known) -> std::cmp::Ordering { self.loud.total_cmp(&other.loud) } }

impl Band {
    fn new(n: usize, low: f32, high: f32, rate: f32) -> Band {
        let all = n / 2 + 1;
        let hz = |bin: usize| bin as f32 * rate / n as f32;
        let up = |f: f32, edge: f32| if edge == 0.0 { 1.0 } else { ((f - edge) / FADE + 0.5).clamp(0.0, 1.0) };
        let mut share: Vec<f32> = (0..all).map(|b| up(hz(b), low) * (1.0 - up(hz(b), high))).collect();
        // The first and the last bin of a real signal have no angle to turn, and nobody hears them.
        (share[0], share[all - 1]) = (0.0, 0.0);
        let first = share.iter().position(|s| *s > 0.0).unwrap_or(0);
        let end = share.iter().rposition(|s| *s > 0.0).map_or(0, |b| b + 1);
        // The same bell on the way in and out. Four of them overlap and add up to 1.5.
        let window = (0..n).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / n as f32).cos()).collect();
        Band {
            n, bins: first..end, share, window, fft: Fft::new(n),
            now: Spectrum::new(all), last: Spectrum::new(all), back: Spectrum::new(all),
            turned: vec![0.0; all], before: vec![0.0; all], loud: vec![0.0; all], loud_before: vec![0.0; all],
            heap: Default::default(), done: vec![false; all], music: vec![[0.0; 2]; n], wave: vec![0.0; n], fresh: true,
        }
    }

    /// Takes the frame around `at`, and the one a quarter length earlier.
    fn look(&mut self, at: f64, read: &mut dyn FnMut(i64, &mut [Frame])) {
        std::mem::swap(&mut self.now, &mut self.last);
        std::mem::swap(&mut self.turned, &mut self.before);
        std::mem::swap(&mut self.loud, &mut self.loud_before);
        let from = at.round() as i64 - self.n as i64 / 2;
        for (to, from) in [(&mut self.now, from), (&mut self.back, from - self.n as i64 / 4)] {
            read(from, &mut self.music);
            for c in 0..2 {
                // Turned around by half, so angles count from the middle of the frame.
                let half = self.n / 2;
                for i in 0..self.n { self.wave[(i + half) % self.n] = self.music[i][c] * self.window[i] }
                self.fft.forward(&self.wave, &mut to.re[c], &mut to.im[c]);
            }
        }
        for b in self.bins.clone() { self.loud[b] = self.now.against(b, &self.now, b).0 }
    }

    /// Works out how far to turn each bin so this frame fits onto the one before, `longer` times further along than
    /// it was in the music. Where the range fades into the one of `other`, a frame around the same moment, both have
    /// to turn alike, or they take away from each other.
    fn turn(&mut self, longer: f32, other: Option<&Band>) {
        let bins = self.bins.clone();
        if std::mem::replace(&mut self.fresh, false) { return self.turned.fill(0.0) }
        self.done[bins.clone()].fill(false);
        self.heap.clear();
        let quiet = self.loud[bins.clone()].iter().fold(0.0f32, |a, b| a.max(*b)) * 1e-10 + 1e-14;
        self.heap.extend(bins.clone().map(|bin| Known { loud: self.loud_before[bin], bin, past: true }));
        if let Some(other) = other {
            for bin in bins.clone() {
                let there = (bin * other.n + self.n / 2) / self.n;
                if !other.bins.contains(&there) || self.loud[bin] < quiet { continue }
                self.done[bin] = true;
                self.turned[bin] = other.turned[there];
                self.heap.push(Known { loud: self.loud[bin], bin, past: false });
            }
        }
        while let Some(Known { bin, past, .. }) = self.heap.pop() {
            if past {
                if self.done[bin] { continue }
                self.done[bin] = true;
                let (re, im) = self.last.against(bin, &self.back, bin);
                self.turned[bin] = self.before[bin] + im.atan2(re);
                self.heap.push(Known { loud: self.loud[bin], bin, past: false });
                continue;
            }
            for (other, sign) in [(bin.wrapping_sub(1), -1.0), (bin + 1, 1.0)] {
                if !bins.contains(&other) || self.done[other] || self.loud[other] < quiet { continue }
                self.done[other] = true;
                let (re, im) = self.now.against(bin.max(other), &self.now, bin.min(other));
                self.turned[other] = self.turned[bin] + sign * (longer - 1.0) * im.atan2(re);
                self.heap.push(Known { loud: self.loud[other], bin: other, past: false });
            }
        }
    }

    /// Lays the frame down.
    fn add<'a>(&mut self, voice: Option<&Voice>, out: impl Iterator<Item = &'a mut Frame>) {
        for b in 0..self.share.len() {
            let mut gain = self.share[b];
            if gain > 0.0 && let Some(voice) = voice { gain *= at(&voice.gains, b as f32 * voice.wave.len() as f32 / self.n as f32) }
            let (s, c) = self.turned[b].sin_cos();
            for ch in 0..2 {
                let (re, im) = (self.now.re[ch][b], self.now.im[ch][b]);
                (self.back.re[ch][b], self.back.im[ch][b]) = (gain * (re * c - im * s), gain * (re * s + im * c));
            }
        }
        let half = self.n / 2;
        for c in 0..2 {
            self.fft.inverse(&self.back.re[c], &self.back.im[c], &mut self.wave);
            for i in 0..self.n { self.music[i][c] = self.wave[(i + half) % self.n] }
        }
        let scale = 1.0 / (1.5 * half as f32);
        for ((to, new), w) in out.zip(&self.music).zip(&self.window) { for c in 0..2 { to[c] += new[c] * w * scale } }
    }
}

/// The envelope: how loud each range of frequencies is, without the single notes.
struct Voice { fft: Fft, rate: f32, loud: Vec<f32>, log: Vec<f32>, none: Vec<f32>, wave: Vec<f32>, gains: Vec<f32>, sums: Vec<[f64; 2]> }

/// Patterns in the frequencies that repeat this often per Hz can be the overtones of a sung note, 70 to 1000 Hz.
const NOTES: std::ops::Range<f32> = 0.001..0.014;
/// The finest pattern in an envelope when no note stands out.
const FINEST: f32 = 0.0045;
/// How far a note's pattern stands out from the rest.
const CLEAR: f32 = 5.0;
const ROUNDS: usize = 4;
const FLOOR: f32 = 1e-8;
/// How much quieter the envelope may make a range of frequencies.
const QUIETER: f64 = 1.5;

impl Voice {
    fn new(n: usize, rate: f32) -> Voice {
        let bins = || vec![0.0; n / 2 + 1];
        Voice { fft: Fft::new(n), rate, loud: bins(), log: bins(), none: bins(), wave: vec![0.0; n], gains: bins(), sums: vec![] }
    }

    /// Finds the envelope, and how much louder each bin has to be to have it `pitch` times higher.
    fn listen(&mut self, band: &Band, pitch: f32) {
        let n = self.wave.len();
        for b in 0..=n / 2 { self.loud[b] = band.now.against(b, &band.now, b).0 }
        // Far below the loudest it is only noise from counting, which changes with every frame.
        let floor = self.loud.iter().fold(0.0f32, |a, b| a.max(*b)) * FLOOR + 1e-9;
        for loud in &mut self.loud { *loud = 0.5 * (*loud + floor).ln() }
        self.log.copy_from_slice(&self.loud);
        let mut keep = 0;
        for round in 0..ROUNDS {
            // The envelope should rest on the tips of the overtones and not run through their middle.
            if round > 0 { for (log, loud) in self.log.iter_mut().zip(&self.loud) { *log = log.max(*loud) } }
            self.none.fill(0.0);
            self.fft.inverse(&self.log, &self.none, &mut self.wave);
            if round == 0 {
                let at = |secs: f32| (secs * self.rate) as usize;
                let range = at(NOTES.start)..at(NOTES.end);
                let usual = (self.wave[range.clone()].iter().map(|x| x * x).sum::<f32>() / range.len() as f32).sqrt();
                let note = range.max_by(|a, b| self.wave[*a].total_cmp(&self.wave[*b])).unwrap_or(0);
                let sung = self.wave[note] > CLEAR * usual;
                keep = at(FINEST).min(if sung { note } else { usize::MAX });
            }
            for i in 0..n {
                let far = i.min(n - i);
                self.wave[i] *= if far >= keep { 0.0 } else { (0.5 + 0.5 * (PI * far as f32 / keep as f32).cos()) * 2.0 / n as f32 };
            }
            self.fft.forward(&self.wave, &mut self.log, &mut self.none);
        }
        // A single high note, like a flute alone, would mostly vanish: where it goes there was nothing. So around
        // each bin, from half to twice as high, things only get a bit quieter.
        self.sums.clear();
        self.sums.push([0.0; 2]);
        let mut sum = [0.0; 2];
        for b in 0..=n / 2 {
            // Higher overtones also lie further apart, so each has to be a bit louder.
            self.gains[b] = (at(&self.log, b as f32 * pitch) - self.log[b]).clamp(-3.0, 2.0).exp() * pitch.sqrt();
            let (loud, gain) = (f64::from(self.loud[b] * 2.0).exp(), f64::from(self.gains[b]));
            sum = [sum[0] + loud, sum[1] + loud * gain * gain];
            self.sums.push(sum);
        }
        for b in 0..=n / 2 {
            let (low, high) = (self.sums[b / 2], self.sums[(b * 2 + 1).min(n / 2 + 1)]);
            self.gains[b] *= (((high[0] - low[0]) / (high[1] - low[1])).sqrt() / QUIETER).clamp(1.0, 20.0) as f32;
        }
    }
}

/// Between two bins.
fn at(bins: &[f32], bin: f32) -> f32 {
    let bin = bin.min(bins.len() as f32 - 1.001);
    let (i, part) = (bin as usize, bin.fract());
    bins[i] + (bins[i + 1] - bins[i]) * part
}

/// Reads sound at another pace, which changes its pitch.
#[derive(Default)]
struct Reader { sound: VecDeque<Frame>, at: f64, table: Vec<f32>, made_for: f64 }

/// Samples on each side that make up a new one, and steps between two samples in the table.
const SIDE: usize = 16;
const FINE: usize = 256;

impl Reader {
    fn push(&mut self, sound: impl Iterator<Item = Frame>) {
        if self.sound.is_empty() { self.sound.resize(SIDE - 1, [0.0; 2]) }
        self.sound.extend(sound);
    }

    fn read(&mut self, pace: f64, mut out: impl FnMut(Frame)) {
        if self.made_for != pace {
            self.made_for = pace;
            // Reading faster pushes the highest notes past what fits, so they go first.
            let cut = (1.0 / pace).min(1.0) * 0.97;
            self.table = (0..=FINE).flat_map(|p| (0..SIDE * 2).map(move |i| {
                let x = i as f64 - (SIDE - 1) as f64 - p as f64 / FINE as f64;
                let bell = (std::f64::consts::FRAC_PI_2 * x / SIDE as f64).cos().max(0.0).powi(2);
                let y = std::f64::consts::PI * x * cut;
                ((if y.abs() < 1e-9 { 1.0 } else { y.sin() / y }) * cut * bell) as f32
            })).collect();
        }
        while self.at as usize + SIDE * 2 <= self.sound.len() {
            let (i, fine) = (self.at as usize, self.at.fract() * FINE as f64);
            let (row, part) = (fine as usize * SIDE * 2, fine.fract() as f32);
            let (a, b) = (&self.table[row..][..SIDE * 2], &self.table[row + SIDE * 2..][..SIDE * 2]);
            let mut sum = [0.0; 2];
            for ((x, a), b) in self.sound.range(i..i + SIDE * 2).zip(a).zip(b) {
                let w = a + (b - a) * part;
                sum[0] += x[0] * w;
                sum[1] += x[1] * w;
            }
            out(sum);
            self.at += pace;
        }
        let gone = self.at as usize;
        self.sound.drain(..gone);
        self.at -= gone as f64;
    }
}

/// Turns the sound down just before a peak that would be too loud, and slowly up again. Frames that were turned add
/// up to higher peaks than the music had, and cutting those off crackles.
struct Limit { frames: VecDeque<Frame>, needs: VecDeque<f32>, gains: VecDeque<f32>, gain: f32 }

/// Samples it looks ahead, 1.5 ms.
const LOOK: usize = 64;
const TOP: f32 = 0.99;

impl Default for Limit {
    fn default() -> Limit { Limit { frames: VecDeque::new(), needs: [1.0; LOOK].into(), gains: [1.0; LOOK].into(), gain: 1.0 } }
}

impl Limit {
    /// Takes a frame and gives back the one `LOOK` earlier.
    fn pass(&mut self, frame: Frame) -> Option<Frame> {
        self.frames.push_back(frame);
        self.needs.pop_front();
        self.needs.push_back((TOP / frame[0].abs().max(frame[1].abs()).max(1e-9)).min(1.0));
        let need = self.needs.iter().fold(1.0f32, |a, b| a.min(*b));
        self.gain = need.min(self.gain + (1.0 - self.gain) * 0.0004);
        self.gains.pop_front();
        self.gains.push_back(self.gain);
        if self.frames.len() < LOOK { return None }
        let gain = self.gains.iter().sum::<f32>() / LOOK as f32;
        self.frames.pop_front().map(|f| f.map(|x| x * gain))
    }
}
