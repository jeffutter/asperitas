//! `asperitas-cli chord-corpus`: run the chord root analyzer over the labelled strums in
//! `audio/chords` and write its accuracy as Markdown. See `docs/reference/chord-root.md`.

use crate::wav_io::read_wav;
use asperitas_dsp::{
    chord_root, ChordEstimate, ChordQuality, Decimator, CHORD_DECIMATION, CHORD_WINDOW,
};
use serde::Deserialize;
use std::fmt::Write as _;
use std::path::Path;

const RATE: u32 = 48_000;
pub(crate) const PITCH_CLASSES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];
/// Where the window starts, in milliseconds into the clip. The first is the one scored in detail;
/// the others show how an early or late press fares.
pub const STARTS_MS: [usize; 4] = [50, 0, 200, 400];

/// Which clips a constant may be tuned on, and which are only for reporting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Split {
    Dev,
    Holdout,
}

impl Split {
    const ALL: [Split; 2] = [Split::Dev, Split::Holdout];

    fn name(self) -> &'static str {
        match self {
            Split::Dev => "dev",
            Split::Holdout => "holdout",
        }
    }
}

/// The columns of `labels.csv` the report uses.
#[derive(Clone, Debug, Deserialize)]
pub struct Label {
    pub file: String,
    pub root: String,
    pub quality: String,
    pub bass: String,
    pub inverted: bool,
    pub root_played: bool,
    pub split: Split,
}

/// The analyzer's answer for one window, and the window's RMS level in dBFS.
#[derive(Clone, Copy)]
pub struct Heard {
    pub estimate: ChordEstimate,
    pub level_db: f32,
}

/// One labelled clip and what the analyzer said at each of [`STARTS_MS`].
pub struct Scored {
    pub label: Label,
    pub heard: [Heard; STARTS_MS.len()],
}

impl Scored {
    /// Whether the window at `STARTS_MS[start]` gave the labelled root.
    pub fn hit(&self, start: usize) -> bool {
        self.heard[start]
            .estimate
            .root
            .is_some_and(|r| PITCH_CLASSES[r as usize] == self.label.root)
    }
}

/// Analyse every clip `labels.csv` in `dir` names, in file order; only those of `split` if given.
pub fn score_corpus(dir: &str, split: Option<Split>) -> Result<Vec<Scored>, String> {
    let path = Path::new(dir).join("labels.csv");
    let mut reader = csv::Reader::from_path(&path)
        .map_err(|e| format!("cannot read '{}': {e}", path.display()))?;
    let mut clips = Vec::new();
    for row in reader.deserialize() {
        let label: Label = row.map_err(|e| format!("bad row in '{}': {e}", path.display()))?;
        if !PITCH_CLASSES.contains(&label.root.as_str()) {
            return Err(format!("{}: unknown root '{}'", label.file, label.root));
        }
        if split.is_none_or(|s| s == label.split) {
            let heard = analyse(&Path::new(dir).join(&label.file).to_string_lossy())?;
            clips.push(Scored { label, heard });
        }
    }
    if clips.is_empty() {
        return Err(format!("no clips to score in '{}'", path.display()));
    }
    Ok(clips)
}

fn analyse(path: &str) -> Result<[Heard; STARTS_MS.len()], String> {
    let (spec, frames) = read_wav(path)?;
    if spec.sample_rate != RATE {
        return Err(format!(
            "'{path}' is at {} Hz, not {RATE}",
            spec.sample_rate
        ));
    }
    let mut decimator = Decimator::new(RATE as f32);
    let x: Vec<f32> = frames
        .iter()
        .filter_map(|f| decimator.tick(0.5 * (f[0] + f[1])))
        .collect();
    let rate = RATE as usize / CHORD_DECIMATION;
    let start = |ms: usize| ms * rate / 1000;
    let need = start(400) + CHORD_WINDOW;
    if x.len() < need {
        return Err(format!(
            "'{path}' is too short: {} ms, need {}",
            x.len() * 1000 / rate,
            need * 1000 / rate
        ));
    }
    Ok(STARTS_MS.map(|ms| {
        let window = &x[start(ms)..][..CHORD_WINDOW];
        let mean_square = window.iter().map(|v| v * v).sum::<f32>() / CHORD_WINDOW as f32;
        Heard {
            estimate: chord_root(window, rate as f32),
            level_db: 10.0 * mean_square.max(1e-12).log10(),
        }
    }))
}

/// Clips and how many of them `start` got right.
fn tally<'a>(clips: impl Iterator<Item = &'a Scored>, start: usize) -> (usize, usize) {
    clips.fold((0, 0), |(hits, n), c| {
        (hits + usize::from(c.hit(start)), n + 1)
    })
}

fn quality_name(q: ChordQuality) -> &'static str {
    match q {
        ChordQuality::Note => "note",
        ChordQuality::Fifth => "5",
        ChordQuality::Major => "maj",
        ChordQuality::Minor => "min",
        ChordQuality::Dominant7 => "7",
        ChordQuality::Minor7 => "min7",
        ChordQuality::Major7 => "maj7",
        ChordQuality::HalfDiminished7 => "hdim7",
        ChordQuality::Major6 => "maj6",
    }
}

fn chord_name(e: &ChordEstimate) -> String {
    match (e.root, e.quality) {
        (Some(r), Some(q)) => format!("{} {}", PITCH_CLASSES[r as usize], quality_name(q)),
        _ => "none".into(),
    }
}

/// The report: roots right by split, quality, inversion and window start, then every clip.
pub fn report(clips: &[Scored]) -> String {
    let splits: Vec<Split> = Split::ALL
        .into_iter()
        .filter(|s| clips.iter().any(|c| c.label.split == *s))
        .collect();
    let mut out = String::new();
    let header = |out: &mut String, first: &str| {
        let _ = write!(out, "| {first} |");
        for s in &splits {
            let _ = write!(out, " {} |", s.name());
        }
        let _ = writeln!(out, "\n|---|{}", "--:|".repeat(splits.len()));
    };
    let row = |out: &mut String, name: &str, start: usize, keep: &dyn Fn(&Label) -> bool| {
        let _ = write!(out, "| {name} |");
        for s in &splits {
            let (hits, n) = tally(
                clips
                    .iter()
                    .filter(|c| c.label.split == *s && keep(&c.label)),
                start,
            );
            if n == 0 {
                out.push_str(" - |");
            } else {
                let _ = write!(out, " {hits} of {n} |");
            }
        }
        out.push('\n');
    };

    let _ = writeln!(
        out,
        "Labelled root found, window starting {} ms into the clip:\n",
        STARTS_MS[0]
    );
    header(&mut out, "Clips");
    row(&mut out, "**root played**", 0, &|l| l.root_played);
    row(&mut out, "root in the bass", 0, &|l| {
        l.root_played && !l.inverted
    });
    row(&mut out, "inverted", 0, &|l| l.root_played && l.inverted);
    for q in ["maj", "min", "5", "7", "min7", "maj7", "hdim7"] {
        row(&mut out, q, 0, &|l| l.root_played && l.quality == q);
    }
    row(&mut out, "rootless", 0, &|l| !l.root_played);

    out.push_str("\nRoot-played clips by where the window starts:\n\n");
    header(&mut out, "Window start");
    let mut order: Vec<usize> = (0..STARTS_MS.len()).collect();
    order.sort_by_key(|i| STARTS_MS[*i]);
    for &i in &order {
        row(&mut out, &format!("{} ms", STARTS_MS[i]), i, &|l| {
            l.root_played
        });
    }

    let _ = writeln!(
        out,
        "\nRoot-played clips missed at the other starts. Level is the window's RMS, and the change is \
         from the {} ms window:\n\n\
         | Window start | Clip | Split | Label | Heard | Confidence | Level dBFS | Change dB |\n\
         |--:|---|---|---|---|--:|--:|--:|",
        STARTS_MS[0]
    );
    for &i in order.iter().filter(|i| **i != 0) {
        for c in clips.iter().filter(|c| c.label.root_played && !c.hit(i)) {
            let h = &c.heard[i];
            let _ = writeln!(
                out,
                "| {} ms | {} | {} | {} {} | {} | {:.2} | {:.0} | {:+.0} |",
                STARTS_MS[i],
                c.label.file.trim_end_matches(".wav"),
                c.label.split.name(),
                c.label.root,
                c.label.quality,
                chord_name(&h.estimate),
                h.estimate.confidence,
                h.level_db,
                h.level_db - c.heard[0].level_db,
            );
        }
    }

    let _ = writeln!(
        out,
        "\nEvery clip, window starting {} ms in:\n\n\
         | Clip | Split | Label | Bass | Heard | Bass heard | Confidence | Root |\n\
         |---|---|---|---|---|---|--:|---|",
        STARTS_MS[0]
    );
    for c in clips {
        let (l, e) = (&c.label, &c.heard[0].estimate);
        let verdict = match (c.hit(0), l.root_played) {
            (true, _) => "ok",
            (false, true) => "**miss**",
            (false, false) => "miss (rootless)",
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} {} | {} | {} | {} | {:.2} | {verdict} |",
            l.file.trim_end_matches(".wav"),
            l.split.name(),
            l.root,
            l.quality,
            l.bass,
            chord_name(e),
            e.bass.map_or("-", |b| PITCH_CLASSES[b as usize]),
            e.confidence,
        );
    }
    out
}

/// Score the corpus in `dir`, write the report to `output` and return it.
pub fn run_corpus(dir: &str, output: &str, split: Option<Split>) -> Result<String, String> {
    let report = report(&score_corpus(dir, split)?);
    std::fs::write(output, &report).map_err(|e| format!("cannot write '{output}': {e}"))?;
    Ok(report)
}
