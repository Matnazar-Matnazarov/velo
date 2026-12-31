//! Where the samples of an MP4 track are and when they are shown.
//!
//! The file describes them in compact tables: runs of equal durations, chunks
//! of neighbouring samples, a list of keyframes. A film several hours long has
//! close to a million samples; writing each out in full would take seconds of
//! processor time on small machines and tens of megabytes. So the tables stay
//! as they are, and a sample is worked out when it is read.

use re_mp4::StblBox;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub offset: u64,
    /// Decode time in track ticks.
    pub dts: i64,
    pub size: u32,
    /// Composition time minus decode time.
    pub cts_offset: i32,
    pub duration: u32,
    pub sync: bool,
}

impl Sample {
    pub fn pts(&self) -> i64 {
        self.dts.saturating_add(self.cts_offset as i64)
    }

    /// Offset and decode time right after this one.
    fn after(&self) -> (u64, i64) {
        (self.offset.saturating_add(self.size as u64), self.dts.saturating_add(self.duration as i64))
    }
}

impl From<&re_mp4::Sample> for Sample {
    fn from(s: &re_mp4::Sample) -> Self {
        Self {
            offset: s.offset,
            dts: s.decode_timestamp,
            size: s.size.try_into().unwrap_or(u32::MAX),
            cts_offset: (s.composition_timestamp - s.decode_timestamp).try_into().unwrap_or(0),
            duration: s.duration.try_into().unwrap_or(0),
            sync: s.is_sync,
        }
    }
}

enum Sizes {
    Same(u32),
    Each(Vec<u32>),
}

enum Chunks {
    Short(Vec<u32>),
    Long(Vec<u64>),
}

impl Chunks {
    fn len(&self) -> usize {
        match self {
            Self::Short(v) => v.len(),
            Self::Long(v) => v.len(),
        }
    }

    fn get(&self, i: usize) -> u64 {
        match self {
            Self::Short(v) => v[i] as u64,
            Self::Long(v) => v[i],
        }
    }
}

/// Chunks from `chunk` on hold `per_chunk` samples each.
struct ChunkRun {
    sample: u32,
    chunk: u32,
    per_chunk: u32,
}

/// Samples from `sample` on last `delta` ticks each.
struct TimeRun {
    sample: u32,
    delta: u32,
    dts: i64,
}

/// The tables of one track. Runs are sorted by their first sample, and the
/// first run starts at sample 0.
pub struct Table {
    len: u32,
    sizes: Sizes,
    chunks: Chunks,
    chunk_runs: Vec<ChunkRun>,
    times: Vec<TimeRun>,
    /// (first sample, composition offset); empty when there are none.
    offsets: Vec<(u32, i32)>,
    /// Keyframes, sorted; `None` when every sample is one.
    sync: Option<Vec<u32>>,
    /// Added to decode times so that the first picture is shown at 0.
    dts_shift: i64,
    /// Added to the composition offsets, see `dts_shift`.
    cts_shift: i64,
    /// Duration of the whole track, which gives that of the last sample.
    duration: u64,
    /// Neighbours given out as one, at most.
    join: u32,
}

/// The run `sample` is in.
fn run<T>(runs: &[T], sample: u32, first: impl Fn(&T) -> u32) -> &T {
    &runs[runs.partition_point(|r| first(r) <= sample).saturating_sub(1)]
}

impl Table {
    /// `duration` is that of the track in its own ticks.
    pub fn new(stbl: StblBox, duration: u64) -> Self {
        let chunks = match (stbl.stco, stbl.co64) {
            (Some(c), _) => Chunks::Short(c.entries),
            (None, Some(c)) => Chunks::Long(c.entries),
            (None, None) => Chunks::Short(Vec::new()),
        };
        let (sizes, count) = if stbl.stsz.sample_size == 0 {
            let mut v = stbl.stsz.sample_sizes;
            v.shrink_to_fit();
            let n = v.len() as u64;
            (Sizes::Each(v), n)
        } else {
            (Sizes::Same(stbl.stsz.sample_size), stbl.stsz.sample_count as u64)
        };

        // A damaged file can promise more samples than its chunks hold or
        // than it has times for; only those with both exist.
        let mut held = 0u64;
        let mut chunk_runs = Vec::with_capacity(stbl.stsc.entries.len());
        for (i, e) in stbl.stsc.entries.iter().enumerate() {
            let end =
                stbl.stsc.entries.get(i + 1).map_or(chunks.len() as u64, |n| (n.first_chunk as u64).saturating_sub(1));
            let first = (e.first_chunk as u64).saturating_sub(1);
            let end = end.min(chunks.len() as u64);
            if end <= first || e.samples_per_chunk == 0 || held >= count {
                continue;
            }
            chunk_runs.push(ChunkRun { sample: held as u32, chunk: first as u32, per_chunk: e.samples_per_chunk });
            held += (end - first) * e.samples_per_chunk as u64;
        }
        let mut timed = 0u64;
        let mut dts = 0i64;
        let mut times = Vec::with_capacity(stbl.stts.entries.len());
        for e in stbl.stts.entries.iter().filter(|e| e.sample_count > 0) {
            if timed >= count {
                break;
            }
            times.push(TimeRun { sample: timed as u32, delta: e.sample_delta, dts });
            timed += e.sample_count as u64;
            dts = dts.saturating_add((e.sample_count as i64).saturating_mul(e.sample_delta as i64));
        }
        let len = count.min(held).min(timed).min(u32::MAX as u64) as u32;

        let mut offsets = Vec::new();
        if let Some(c) = stbl.ctts {
            offsets.reserve_exact(c.entries.len());
            let mut at = 0u64;
            for e in c.entries.iter().filter(|e| e.sample_count > 0) {
                if at >= len as u64 {
                    break;
                }
                // Encoders often write a run for every sample.
                if offsets.last().is_none_or(|&(_, o)| o != e.sample_offset) {
                    offsets.push((at as u32, e.sample_offset));
                }
                at += e.sample_count as u64;
            }
            offsets.shrink_to_fit();
        }
        let sync = stbl.stss.map(|s| {
            let mut v: Vec<u32> = s.entries.iter().filter_map(|n| n.checked_sub(1)).filter(|&n| n < len).collect();
            v.sort_unstable();
            v.dedup();
            v
        });

        let mut table =
            Self { len, sizes, chunks, chunk_runs, times, offsets, sync, dts_shift: 0, cts_shift: 0, duration, join: 1 };
        // The earliest picture is shown at 0. Negative offsets are taken out
        // of the decode times instead, as FFmpeg does. Within a run the first
        // sample is the earliest one.
        let earliest = table.offsets.iter().map(|&(i, o)| table.raw_dts(i).saturating_add(o as i64)).min().unwrap_or(0);
        let lowest = table.offsets.iter().map(|&(_, o)| o as i64).min().unwrap_or(0).min(0);
        table.dts_shift = lowest.saturating_sub(earliest);
        table.cts_shift = -lowest;
        table
    }

    /// When the first picture is shown according to the tables, in ticks,
    /// before it is moved to 0.
    pub fn earliest(&self) -> i64 {
        -self.cts_shift.saturating_add(self.dts_shift)
    }

    /// For sound that is not compressed: a sample is a few bytes (`size`,
    /// whatever the file says), so up to `count` are read at once.
    pub fn joined(mut self, size: u32, count: u32) -> Self {
        self.sizes = Sizes::Same(size);
        self.join = count.max(1);
        self
    }

    /// How many samples go together from `i` on: neighbours in one chunk.
    fn together(&self, i: u32) -> u32 {
        if self.join == 1 {
            return 1;
        }
        let r = run(&self.chunk_runs, i, |r| r.sample);
        let left = r.per_chunk - (i - r.sample) % r.per_chunk;
        left.min(self.join).min(self.len - i)
    }

    fn raw_dts(&self, i: u32) -> i64 {
        let r = run(&self.times, i, |r| r.sample);
        r.dts.saturating_add((i - r.sample) as i64 * r.delta as i64)
    }

    fn dts(&self, i: u32) -> i64 {
        self.raw_dts(i).saturating_add(self.dts_shift)
    }

    fn cts_offset(&self, i: u32) -> i64 {
        let o = if self.offsets.is_empty() { 0 } else { run(&self.offsets, i, |r| r.0).1 };
        o as i64 + self.cts_shift
    }

    fn size(&self, i: u32) -> u32 {
        match &self.sizes {
            Sizes::Same(s) => *s,
            Sizes::Each(v) => v[i as usize],
        }
    }

    /// The chunk of a sample, and the first sample in it.
    fn chunk(&self, i: u32) -> (usize, u32) {
        let r = run(&self.chunk_runs, i, |r| r.sample);
        let n = (i - r.sample) / r.per_chunk;
        ((r.chunk + n) as usize, r.sample + n * r.per_chunk)
    }

    fn get(&self, i: u32, offset: u64) -> Sample {
        let duration = if i + 1 == self.len {
            self.duration.saturating_sub(self.raw_dts(i).max(0) as u64).try_into().unwrap_or(0)
        } else {
            run(&self.times, i, |r| r.sample).delta
        };
        Sample {
            offset,
            dts: self.dts(i),
            size: self.size(i),
            cts_offset: self.cts_offset(i).try_into().unwrap_or(0),
            duration,
            sync: self.sync.as_ref().is_none_or(|s| s.binary_search(&i).is_ok()),
        }
    }
}

/// Samples of a file recorded in fragments, which describe them piece by
/// piece all over the file. Collected at the start, as small as they go.
#[derive(Default)]
pub struct Pieces {
    each: Vec<Piece>,
    /// Neighbours: every sample but the first follows the one before it, both
    /// in the file and in time.
    runs: Vec<PieceRun>,
    sync: Vec<u32>,
    /// Offset and decode time right after the last sample.
    end: (u64, i64),
}

struct Piece {
    size: u32,
    duration: u32,
    cts_offset: i32,
}

struct PieceRun {
    sample: u32,
    offset: u64,
    dts: i64,
}

impl Pieces {
    /// Adding up a run to find a sample in it has to stay quick.
    const LONGEST: u32 = 256;

    pub fn push(&mut self, s: Sample) {
        let i = self.each.len() as u32;
        let follows = self.runs.last().is_some_and(|r| i - r.sample < Self::LONGEST && self.end == (s.offset, s.dts));
        if !follows {
            self.runs.push(PieceRun { sample: i, offset: s.offset, dts: s.dts });
        }
        self.each.push(Piece { size: s.size, duration: s.duration, cts_offset: s.cts_offset });
        if s.sync {
            self.sync.push(i);
        }
        self.end = s.after();
    }

    /// Gives back the memory set aside for more samples.
    pub fn finish(&mut self) {
        self.each.shrink_to_fit();
        self.runs.shrink_to_fit();
        self.sync.shrink_to_fit();
    }

    /// Offset and decode time of sample `i`.
    fn place(&self, i: u32) -> (u64, i64) {
        let r = run(&self.runs, i, |r| r.sample);
        self.each[r.sample as usize..i as usize].iter().fold((r.offset, r.dts), |(offset, dts), p| {
            (offset.saturating_add(p.size as u64), dts.saturating_add(p.duration as i64))
        })
    }

    /// Where the next sample goes when nothing else is said.
    pub fn end(&self) -> Option<(u64, i64)> {
        (!self.each.is_empty()).then_some(self.end)
    }

    fn get(&self, i: u32, (offset, dts): (u64, i64)) -> Sample {
        let p = &self.each[i as usize];
        let sync = self.sync.binary_search(&i).is_ok();
        Sample { offset, dts, size: p.size, cts_offset: p.cts_offset, duration: p.duration, sync }
    }
}

enum Source {
    Table(Table),
    Pieces(Pieces),
}

/// The samples of a track, and the one to read next.
pub struct Samples {
    source: Source,
    cursor: u32,
    /// Offset (and decode time, of a piece) of the next sample when it
    /// follows the one just read.
    place: Option<(u64, i64)>,
}

impl Samples {
    pub fn table(t: Table) -> Self {
        Self { source: Source::Table(t), cursor: 0, place: None }
    }

    pub fn pieces(p: Pieces) -> Self {
        Self { source: Source::Pieces(p), cursor: 0, place: None }
    }

    fn len(&self) -> u32 {
        match &self.source {
            Source::Table(t) => t.len,
            Source::Pieces(p) => p.each.len() as u32,
        }
    }

    fn dts(&self, i: u32) -> i64 {
        match &self.source {
            Source::Table(t) => t.dts(i),
            Source::Pieces(p) => self.place.filter(|_| i == self.cursor).unwrap_or_else(|| p.place(i)).1,
        }
    }

    fn pts(&self, i: u32) -> i64 {
        let offset = match &self.source {
            Source::Table(t) => t.cts_offset(i),
            Source::Pieces(p) => p.each[i as usize].cts_offset as i64,
        };
        self.dts(i).saturating_add(offset)
    }

    /// When the last sample is over, in ticks.
    pub fn end(&self) -> u64 {
        let Some(last) = self.len().checked_sub(1) else { return 0 };
        let length = match &self.source {
            Source::Table(t) => t.get(last, 0).duration,
            Source::Pieces(p) => p.each[last as usize].duration,
        };
        self.pts(last).max(0) as u64 + length as u64
    }

    /// Decode time of the next sample.
    pub fn next_dts(&self) -> Option<i64> {
        (self.cursor < self.len()).then(|| self.dts(self.cursor))
    }

    pub fn next_pts(&self) -> Option<i64> {
        (self.cursor < self.len()).then(|| self.pts(self.cursor))
    }

    /// Takes the next sample.
    pub fn next(&mut self) -> Option<Sample> {
        let i = self.cursor;
        if i >= self.len() {
            return None;
        }
        self.cursor += 1;
        let t = match &self.source {
            Source::Pieces(p) => {
                let s = p.get(i, self.place.unwrap_or_else(|| p.place(i)));
                let last = p.runs.binary_search_by_key(&(i + 1), |r| r.sample).is_ok();
                self.place = (!last).then(|| s.after());
                return Some(s);
            }
            Source::Table(t) => t,
        };
        let (chunk, first) = t.chunk(i);
        let offset = self.place.filter(|_| i != first).map(|p| p.0).unwrap_or_else(|| {
            let before: u64 = match &t.sizes {
                Sizes::Same(s) => (i - first) as u64 * *s as u64,
                Sizes::Each(v) => v[first as usize..i as usize].iter().map(|&s| s as u64).sum(),
            };
            t.chunks.get(chunk).saturating_add(before)
        });
        let mut s = t.get(i, offset);
        let n = t.together(i);
        if n > 1 {
            s.size = s.size.saturating_mul(n);
            let last = t.get(i + n - 1, 0);
            s.duration = (last.dts - s.dts + last.duration as i64).try_into().unwrap_or(0);
            self.cursor = i + n;
        }
        self.place = Some(s.after());
        Some(s)
    }

    /// Keyframes, the last one first.
    fn sync_backwards(&self) -> Box<dyn Iterator<Item = u32> + '_> {
        match &self.source {
            Source::Table(Table { sync: Some(s), .. }) => Box::new(s.iter().rev().copied()),
            Source::Table(t) => Box::new((0..t.len).rev()),
            Source::Pieces(p) => Box::new(p.sync.iter().rev().copied()),
        }
    }

    /// Times at which keyframes are shown, sorted.
    pub fn keyframes(&self) -> Vec<i64> {
        let mut k: Vec<i64> = self.sync_backwards().map(|i| self.pts(i)).collect();
        k.sort_unstable();
        k
    }

    fn go(&mut self, i: u32) {
        self.cursor = i;
        self.place = None;
    }

    /// Continues at the first sample.
    pub fn restart(&mut self) {
        self.go(0);
    }

    /// Continues at the last keyframe `wanted` accepts by the time it is
    /// shown at, or at the start.
    pub fn seek_keyframe(&mut self, wanted: impl Fn(i64) -> bool) {
        let i = self.sync_backwards().find(|&i| wanted(self.pts(i))).unwrap_or(0);
        self.go(i);
    }

    /// Continues one sample earlier.
    pub fn back(&mut self) {
        self.go(self.cursor.saturating_sub(1));
    }

    /// Continues at the first sample whose decode time is not `before`.
    pub fn seek_dts(&mut self, before: impl Fn(i64) -> bool) {
        let (mut from, mut to) = (0, self.len());
        while from < to {
            let mid = from + (to - from) / 2;
            if before(self.dts(mid)) { from = mid + 1 } else { to = mid }
        }
        self.go(from);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use re_mp4::{ReadBox, StcoBox, StssBox, StszBox};

    /// A table as it is in a file: header, version and flags, then numbers.
    fn table<T: for<'a> ReadBox<&'a mut std::io::Cursor<Vec<u8>>>>(numbers: &[i32]) -> T {
        let mut bytes = vec![0u8; 12];
        bytes.extend(numbers.iter().flat_map(|n| n.to_be_bytes()));
        let size = bytes.len() as u64;
        let mut c = std::io::Cursor::new(bytes);
        c.set_position(8);
        T::read_box(&mut c, size).unwrap()
    }

    fn stbl() -> StblBox {
        StblBox {
            stts: table(&[2, 3, 10, 4, 20]),
            ctts: Some(table(&[3, 1, 10, 1, 30, 5, -10])),
            stss: Some(StssBox { entries: vec![1, 5], ..Default::default() }),
            stsc: table(&[2, 1, 2, 1, 3, 3, 1]),
            stsz: StszBox { sample_count: 7, sample_sizes: vec![5, 6, 7, 8, 9, 10, 11], ..Default::default() },
            stco: Some(StcoBox { entries: vec![100, 200, 300], ..Default::default() }),
            ..Default::default()
        }
    }

    fn all(s: &mut Samples) -> Vec<Sample> {
        std::iter::from_fn(|| s.next()).collect()
    }

    #[test]
    fn samples_are_worked_out_from_the_tables() {
        let got = all(&mut Samples::table(Table::new(stbl(), 120)));
        let column = |f: fn(&Sample) -> i64| got.iter().map(f).collect::<Vec<_>>();
        assert_eq!(column(|s| s.offset as i64), [100, 105, 200, 207, 300, 309, 319]);
        assert_eq!(column(|s| s.size as i64), [5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(column(|s| s.duration as i64), [10, 10, 10, 20, 20, 20, 30]);
        assert_eq!(column(|s| s.sync as i64), [1, 0, 0, 0, 1, 0, 0]);
        // The earliest picture (sample 0 and 2 at 10) is shown at 0, and
        // nothing is shown before it is decoded.
        assert_eq!(column(|s| s.pts()), [0, 30, 0, 10, 30, 50, 70]);
        assert_eq!(column(|s| s.dts), [-20, -10, 0, 10, 30, 50, 70]);
    }

    #[test]
    fn reading_can_go_on_anywhere() {
        let mut s = Samples::table(Table::new(stbl(), 120));
        let whole = all(&mut s);
        for i in 0..whole.len() {
            s.go(i as u32);
            assert_eq!(all(&mut s), whole[i..]);
        }
        s.seek_dts(|t| t < 11);
        assert_eq!(s.next_dts(), Some(30));
        s.seek_dts(|_| true);
        assert_eq!((s.next_dts(), s.next()), (None, None));
        s.seek_keyframe(|t| t <= 29);
        assert_eq!(s.next(), Some(whole[0]));
        s.seek_keyframe(|t| t <= 30);
        assert_eq!(s.next(), Some(whole[4]));
        assert_eq!(s.keyframes(), [0, 30]);
    }

    #[test]
    fn pieces_give_back_what_was_put_in() {
        let whole = all(&mut Samples::table(Table::new(stbl(), 120)));
        // Long enough for several runs, with gaps in the file and in time.
        let long: Vec<Sample> = (0..100u64)
            .flat_map(|n| {
                whole.iter().map(move |s| Sample { offset: s.offset + n * 230, dts: s.dts + n as i64 * 130, ..*s })
            })
            .collect();
        let mut pieces = Pieces::default();
        assert_eq!(pieces.end(), None);
        long.iter().for_each(|&s| pieces.push(s));
        let mut s = Samples::pieces(pieces);
        assert_eq!(all(&mut s), long);
        for i in [0, 1, 6, 7, 255, 256, 257, 699] {
            s.go(i);
            assert_eq!(s.next_dts(), Some(long[i as usize].dts));
            assert_eq!(all(&mut s), long[i as usize..]);
        }
        s.seek_dts(|t| t < 1300);
        assert_eq!(s.next_dts(), long.iter().map(|s| s.dts).find(|&t| t >= 1300));
        assert_eq!(s.keyframes().len(), 200);
    }

    /// Tables that contradict each other give fewer samples, never a crash.
    #[test]
    fn damaged_tables_are_cut_short() {
        let count = |change: fn(&mut StblBox)| {
            let mut b = stbl();
            change(&mut b);
            let mut s = Samples::table(Table::new(b, 120));
            s.keyframes();
            s.seek_dts(|t| t < 30);
            s.seek_keyframe(|_| true);
            s.go(0);
            all(&mut s).len()
        };
        assert_eq!(count(|_| {}), 7);
        assert_eq!(count(|b| b.stco = None), 0);
        assert_eq!(count(|b| b.stsc.entries.clear()), 0);
        assert_eq!(count(|b| b.stts.entries.clear()), 0);
        assert_eq!(count(|b| b.stts.entries.truncate(1)), 3);
        assert_eq!(count(|b| b.stco.as_mut().unwrap().entries.truncate(1)), 2);
        assert_eq!(count(|b| b.stsc.entries[1].first_chunk = 0), 7);
        assert_eq!(count(|b| b.stsc.entries[0].samples_per_chunk = u32::MAX), 7);
        assert_eq!(count(|b| b.stss.as_mut().unwrap().entries = vec![0, 9, u32::MAX]), 7);
        assert_eq!(count(|b| b.ctts.as_mut().unwrap().entries.truncate(1)), 7);
        assert_eq!(count(|b| b.ctts.as_mut().unwrap().entries.clear()), 7);
        // Billions of samples of one size in a small file.
        assert_eq!(count(|b| b.stsz = StszBox { sample_size: 1, sample_count: u32::MAX, ..Default::default() }), 7);
    }
}
