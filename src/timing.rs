//! Measuring what a command costs over several runs, and telling whether
//! two such measurements differ by more than their runs do among
//! themselves. One run says little: the same program on the same machine
//! takes a different time each run, and a difference smaller than that is
//! not a result.

use std::io;
use std::time::{Duration, Instant};

use crate::command::{Cost, Finished};

/// How many runs are made when the model does not say.
pub const USUAL_RUNS: usize = 5;
/// The fewest runs that can show a difference: with 4 runs of each, the
/// surest result has one chance in 35 of being chance; with 3, one in 10.
pub const FEWEST_RUNS: usize = 4;
pub const MOST_RUNS: usize = 20;
/// A difference is called shown when runs as far apart as these would come
/// by chance less often than this.
const SHOWN_BELOW: f64 = 0.05;
/// How many times the shell is started with nothing to run, to learn what
/// its own start costs.
const SHELL_RUNS: usize = 5;
/// The command that does nothing.
const NOTHING: &str = ":";
/// Under this much of a difference in time, two measurements made at
/// different moments may differ by the state of the machine alone.
const SMALL_CHANGE: f64 = 0.10;

/// The counted runs of one command.
#[derive(Clone, Debug)]
pub struct Measurement {
    pub command: String,
    pub runs: Vec<Cost>,
    pub taken: Instant,
}

/// What [`take`] measured.
#[derive(Debug)]
pub struct Taken {
    /// The counted runs of each command, in the order the commands were
    /// given, with the shell's own start taken off.
    pub runs: Vec<Vec<Cost>>,
    /// What starting the shell costs by itself.
    pub shell: Cost,
    /// How many runs were asked for; more than were made if the time one
    /// measurement may take ran short.
    pub asked: usize,
}

/// Measures `commands` with `run`, which runs one and says what it cost:
/// first the shell with nothing to do, then each command once without
/// counting it, then `runs` rounds of every command in turn, so that what
/// changes on the machine meanwhile falls on all of them alike. Fewer
/// rounds are made if `runs` of them would take longer than `budget`. A run
/// that fails ends the measurement, with why as the error.
pub fn take(
    commands: &[&str],
    runs: usize,
    budget: Duration,
    mut run: impl FnMut(&str) -> io::Result<(Finished, Cost)>,
) -> Result<Taken, String> {
    let mut once = |command: &str| -> Result<Cost, String> {
        let (finished, cost) = run(command).map_err(|cause| format!("The command could not be started: {cause}."))?;
        match finished.exit_code {
            _ if finished.timed_out => Err(format!(
                "A run of `{command}` was stopped: it ran past the time one run may take. Measure something smaller: one case, a smaller input."
            )),
            Some(0) => Ok(cost),
            Some(code) => Err(format!(
                "`{command}` failed with exit code {code}, so there is nothing to measure. If that is how it ends when it works, put `; true` after it.\n{}",
                finished.output
            )),
            None => Err("The measurement was stopped.".to_string()),
        }
    };

    let mut spent = Duration::ZERO;
    let mut empty = Vec::new();
    for _ in 0..SHELL_RUNS {
        // A shell that cannot run nothing will not run the command either,
        // and that run says why.
        let Ok(cost) = once(NOTHING) else { break };
        spent += cost.time;
        empty.push(cost);
    }
    let shell = match empty.is_empty() {
        true => Cost::default(),
        false => Cost {
            time: Duration::from_secs_f64(spread(&values(&empty, Kind::Time)).median),
            processor: Duration::from_secs_f64(spread(&values(&empty, Kind::Processor)).median),
            memory: spread(&values(&empty, Kind::Memory)).median as u64,
        },
    };

    let mut round = Duration::ZERO;
    for command in commands {
        round += once(command)?.time;
    }
    spent += round;
    let fit = match round.is_zero() {
        true => runs,
        false => (budget.saturating_sub(spent).as_secs_f64() / round.as_secs_f64()) as usize,
    };
    if fit < FEWEST_RUNS.min(runs) {
        return Err(format!(
            "One run takes {}, so {FEWEST_RUNS} runs, the fewest that can show anything, do not fit in the {} minutes a measurement may take. Measure something smaller: one case, a smaller input.",
            time_text(round.as_secs_f64() / commands.len().max(1) as f64),
            budget.as_secs() / 60
        ));
    }

    let mut measured = vec![Vec::new(); commands.len()];
    for _ in 0..runs.min(fit) {
        for (command, measured) in commands.iter().zip(&mut measured) {
            let cost = once(command)?;
            measured.push(Cost {
                time: cost.time.saturating_sub(shell.time),
                processor: cost.processor.saturating_sub(shell.processor),
                memory: cost.memory,
            });
        }
    }
    Ok(Taken { runs: measured, shell, asked: runs })
}

/// One of the three things a run costs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Time,
    Processor,
    Memory,
}

impl Kind {
    const ALL: [Kind; 3] = [Kind::Time, Kind::Processor, Kind::Memory];

    fn name(self) -> &'static str {
        match self {
            Kind::Time => "time",
            Kind::Processor => "processor",
            Kind::Memory => "memory",
        }
    }

    fn text(self, value: f64) -> String {
        match self {
            Kind::Time | Kind::Processor => time_text(value),
            Kind::Memory => memory_text(value),
        }
    }
}

/// The runs' cost of one kind: seconds, or bytes.
fn values(runs: &[Cost], kind: Kind) -> Vec<f64> {
    let value = |cost: &Cost| match kind {
        Kind::Time => cost.time.as_secs_f64(),
        Kind::Processor => cost.processor.as_secs_f64(),
        Kind::Memory => cost.memory as f64,
    };
    runs.iter().map(value).collect()
}

/// The middle of some values and how far apart they lie.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spread {
    pub median: f64,
    pub lowest: f64,
    pub highest: f64,
}

/// The spread of `values`, of which there has to be one at least.
pub fn spread(values: &[f64]) -> Spread {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    let median = match sorted.len() % 2 {
        0 => (sorted[middle - 1] + sorted[middle]) / 2.,
        _ => sorted[middle],
    };
    Spread { median, lowest: sorted[0], highest: sorted[sorted.len() - 1] }
}

/// How often two sets of runs would lie as far apart as these do, or
/// farther, if nothing set them apart: 1 for runs fully mixed, near 0 for
/// runs that could hardly be more apart.
///
/// This is the rank sum test, counted exactly. All the runs are put in
/// order and given their places (runs that tie share theirs); if nothing
/// tells the two sets apart, every way of dealing those places out between
/// them is as likely as any other. The answer is the share of the deals in
/// which the places of one set add up at least as far from the middle as
/// they did here. It asks nothing of how the times are spread, and one
/// stray run cannot swing it, which is why it is used rather than a
/// comparison of averages.
pub fn chance(first: &[f64], second: &[f64]) -> f64 {
    let (count, all) = (first.len(), first.len() + second.len());
    if first.is_empty() || second.is_empty() {
        return 1.;
    }
    let mut ordered: Vec<(f64, bool)> = first.iter().map(|value| (*value, true)).chain(second.iter().map(|value| (*value, false))).collect();
    ordered.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Twice each place, so that the shared place of runs that tie, which
    // may fall between two whole ones, is a whole number.
    let mut places = vec![0; all];
    let mut start = 0;
    while start < all {
        let mut end = start + 1;
        while end < all && ordered[end].0 == ordered[start].0 {
            end += 1;
        }
        places[start..end].fill(start + 1 + end);
        start = end;
    }
    let seen: usize = ordered.iter().zip(&places).filter(|((_, is_first), _)| *is_first).map(|(_, place)| place).sum();

    // ways[n][sum]: in how many ways n of the places looked at so far add
    // up to sum.
    let most = all * (all + 1);
    let mut ways = vec![vec![0f64; most + 1]; count + 1];
    ways[0][0] = 1.;
    for place in &places {
        for taken in (1..=count).rev() {
            for sum in (*place..=most).rev() {
                ways[taken][sum] += ways[taken - 1][sum - place];
            }
        }
    }
    let middle = count * (all + 1);
    let off = seen.abs_diff(middle);
    let (mut as_far, mut total) = (0., 0.);
    for (sum, ways) in ways[count].iter().enumerate() {
        total += ways;
        if sum.abs_diff(middle) >= off {
            as_far += ways;
        }
    }
    as_far / total
}

/// What a comparison of two sets of runs came to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    /// The second set costs less, by more than chance would have it.
    Less,
    More,
    /// The runs do not tell the two apart.
    NotShown,
}

#[derive(Clone, Copy, Debug)]
pub struct Comparison {
    pub before: Spread,
    pub after: Spread,
    /// By how much the middle moved, as a share of where it was: -0.25 for
    /// a quarter less. `None` when it was nothing before.
    pub change: Option<f64>,
    /// See [`chance`].
    pub chance: f64,
    pub verdict: Verdict,
}

pub fn compare(before: &[f64], after: &[f64]) -> Comparison {
    let (was, is) = (spread(before), spread(after));
    let chance = chance(before, after);
    let verdict = match chance < SHOWN_BELOW {
        true if is.median < was.median => Verdict::Less,
        true if is.median > was.median => Verdict::More,
        _ => Verdict::NotShown,
    };
    let change = (was.median > 0.).then(|| (is.median - was.median) / was.median);
    Comparison { before: was, after: is, change, chance, verdict }
}

/// A measurement in words: for the model in full, and in short for the
/// card the user sees.
pub struct Report {
    /// What it came to, in a few words.
    pub headline: String,
    /// The numbers, a line for each kind of cost.
    pub shown: String,
    /// Everything, for the model.
    pub told: String,
}

/// What a measurement is compared to.
pub enum Against<'a> {
    Nothing,
    /// A measurement kept earlier in the conversation under a name.
    Earlier(&'a str, &'a Measurement),
    /// Another command, run in turn with the one measured.
    InTurn(&'a Measurement),
}

/// Puts a measurement of `measured` into words, and how it stands against
/// what it is compared to.
pub fn report(measured: &Measurement, shell: Cost, asked: usize, against: Against) -> Report {
    let count = measured.runs.len();
    let mut told = format!("{count} runs of: {}\n", measured.command);
    told.push_str(&format!(
        "One more run was made first and not counted. The shell's own start, {}, is taken off the times.\n",
        time_text(shell.time.as_secs_f64())
    ));
    if count < asked {
        told.push_str(&format!("{asked} runs were asked for; {count} fit in the time one measurement may take.\n"));
    }
    let own = summary(&measured.runs);
    told.push_str(&own);
    let time = spread(&values(&measured.runs, Kind::Time));
    if time.median < shell.time.as_secs_f64() {
        told.push_str(
            "Each run is shorter than the start of the shell it runs in, so these times are rough. Measure more work to be sure of them: a loop, a larger input.\n",
        );
    }

    let (other, label, apart) = match against {
        Against::Nothing => {
            let headline = format!("{}, the median of {count} runs", time_text(time.median));
            return Report { headline, shown: own.trim_end().to_string(), told };
        }
        Against::Earlier(name, earlier) => {
            let apart = measured.taken.saturating_duration_since(earlier.taken);
            (earlier, format!("\"{name}\""), Some(apart))
        }
        Against::InTurn(other) => (other, "the other".to_string(), None),
    };
    told.push('\n');
    match apart {
        Some(apart) => told.push_str(&format!(
            "Against {label}, {} runs of: {}\nmeasured {} before:\n",
            other.runs.len(),
            other.command,
            span_text(apart)
        )),
        None => told.push_str(&format!(
            "Against {} runs of: {}\nmade in turn with these, so the two saw the machine in the same state:\n",
            other.runs.len(),
            other.command
        )),
    }
    let mut lines = String::new();
    let mut in_time = None;
    for kind in Kind::ALL {
        let comparison = compare(&values(&other.runs, kind), &values(&measured.runs, kind));
        lines.push_str(&format!("{:<10} {}\n", kind.name(), comparison_text(kind, &comparison)));
        if kind == Kind::Time {
            in_time = Some(comparison);
        }
    }
    told.push_str(&lines);
    let in_time = in_time.expect("time is one of the kinds");
    let moved = in_time.change.map(change_text).unwrap_or_default();
    let headline = match in_time.verdict {
        Verdict::Less | Verdict::More => format!("{moved} time than {label}"),
        Verdict::NotShown => format!("No difference in time from {label} shown"),
    };
    let small = in_time.change.is_some_and(|change| change.abs() < SMALL_CHANGE);
    if let (Some(apart), true, true) = (apart, small, in_time.verdict != Verdict::NotShown) {
        told.push_str(&format!(
            "The two were measured {} apart, and a difference in time this small can be the state of the machine rather than the change. To be sure of it, keep both versions and measure with compare_command, which runs them in turn.\n",
            span_text(apart)
        ));
    }
    if in_time.verdict == Verdict::NotShown {
        told.push_str(
            "Not shown means the runs of the two overlap too much to tell them apart: do not report a gain or a loss in it. More runs can show a smaller difference.\n",
        );
    }
    Report { headline, shown: lines.trim_end().to_string(), told }
}

/// The spread of each kind of cost over `runs`, a line for each.
fn summary(runs: &[Cost]) -> String {
    let mut lines = String::new();
    for kind in Kind::ALL {
        let spread = spread(&values(runs, kind));
        lines.push_str(&format!(
            "{:<10} median {}, from {} to {}\n",
            kind.name(),
            kind.text(spread.median),
            kind.text(spread.lowest),
            kind.text(spread.highest)
        ));
    }
    lines
}

fn comparison_text(kind: Kind, comparison: &Comparison) -> String {
    let moved = format!("{} → {}", kind.text(comparison.before.median), kind.text(comparison.after.median));
    let change = comparison.change.map(change_text);
    let odds = odds_text(comparison.chance);
    match (comparison.verdict, change) {
        (Verdict::NotShown, Some(change)) if comparison.before.median != comparison.after.median => {
            format!("{moved}, {change}: not shown (runs differ this much by chance {odds})")
        }
        (Verdict::NotShown, _) => format!("{moved}: no difference shown"),
        (_, Some(change)) => format!("{moved}, {change}: shown (by chance {odds})"),
        (_, None) => format!("{moved}: shown (by chance {odds})"),
    }
}

/// "26% less", "3.1% more".
fn change_text(change: f64) -> String {
    let percent = change.abs() * 100.;
    let way = if change < 0. { "less" } else { "more" };
    match percent < 9.95 {
        true => format!("{percent:.1}% {way}"),
        false => format!("{percent:.0}% {way}"),
    }
}

/// A chance as people say it: "1 time in 126".
fn odds_text(chance: f64) -> String {
    match chance {
        chance if chance > 0.75 => "nearly always".to_string(),
        chance if chance > 0.4 => "about half the time".to_string(),
        chance => format!("1 time in {:.0}", 1. / chance),
    }
}

/// Seconds, as a time of three figures or so: "412 ms", "1.24 s".
pub fn time_text(seconds: f64) -> String {
    let milliseconds = seconds * 1000.;
    match milliseconds {
        ms if ms < 9.995 => format!("{ms:.2} ms"),
        ms if ms < 99.95 => format!("{ms:.1} ms"),
        ms if ms < 999.5 => format!("{ms:.0} ms"),
        _ if seconds < 99.95 => format!("{seconds:.2} s"),
        _ => format!("{seconds:.0} s"),
    }
}

/// Bytes, as megabytes or gigabytes.
fn memory_text(bytes: f64) -> String {
    let megabytes = bytes / (1024. * 1024.);
    match megabytes {
        mb if mb < 99.95 => format!("{mb:.1} MB"),
        mb if mb < 1023.5 => format!("{mb:.0} MB"),
        mb => format!("{:.2} GB", mb / 1024.),
    }
}

/// A length of time between two measurements: "40 seconds", "3 minutes".
fn span_text(span: Duration) -> String {
    let seconds = span.as_secs();
    let (count, unit) = match seconds {
        0..90 => (seconds, "second"),
        90..5400 => ((seconds + 30) / 60, "minute"),
        _ => ((seconds + 1800) / 3600, "hour"),
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(milliseconds: u64) -> Duration {
        Duration::from_millis(milliseconds)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    /// [`chance`], by going through every way of dealing the runs out.
    fn chance_by_hand(first: &[f64], second: &[f64]) -> f64 {
        let all: Vec<f64> = first.iter().chain(second).copied().collect();
        // The place of a value: runs below it, and half of those that tie.
        let place = |value: f64| -> f64 {
            let below = all.iter().filter(|other| **other < value).count() as f64;
            let same = all.iter().filter(|other| **other == value).count() as f64;
            below + (same + 1.) / 2.
        };
        let middle = first.len() as f64 * (all.len() as f64 + 1.) / 2.;
        let seen: f64 = first.iter().map(|value| place(*value)).sum();
        let (mut as_far, mut total) = (0u32, 0u32);
        for deal in 0u32..1 << all.len() {
            if deal.count_ones() as usize != first.len() {
                continue;
            }
            let sum: f64 = (0..all.len()).filter(|index| deal & (1 << index) != 0).map(|index| place(all[index])).sum();
            total += 1;
            if (sum - middle).abs() >= (seen - middle).abs() - 1e-9 {
                as_far += 1;
            }
        }
        f64::from(as_far) / f64::from(total)
    }

    #[test]
    fn the_middle_and_the_ends_of_some_values() {
        assert_eq!(spread(&[3., 1., 2.]), Spread { median: 2., lowest: 1., highest: 3. });
        assert_eq!(spread(&[4., 1., 2., 3.]), Spread { median: 2.5, lowest: 1., highest: 4. });
        assert_eq!(spread(&[7.]), Spread { median: 7., lowest: 7., highest: 7. });
    }

    #[test]
    fn runs_wholly_apart_are_as_unlikely_as_the_deals_allow() {
        // Of the 252 ways to deal ten places five and five, two put one
        // set wholly below the other.
        assert!(close(chance(&[1., 2., 3., 4., 5.], &[6., 7., 8., 9., 10.]), 2. / 252.));
        assert!(close(chance(&[6., 7., 8., 9., 10.], &[1., 2., 3., 4., 5.]), 2. / 252.));
        assert!(close(chance(&[1., 2., 3., 4.], &[5., 6., 7., 8.]), 2. / 70.));
        // Three runs of each can never show anything.
        assert!(close(chance(&[1., 2., 3.], &[4., 5., 6.]), 0.1));
        // One stray run does not undo the rest: 4 deals are as lopsided
        // or more with the run one place out, 8 with it two places out.
        assert!(close(chance(&[1., 2., 3., 4., 6.], &[5., 7., 8., 9., 10.]), 4. / 252.));
        assert!(close(chance(&[1., 2., 3., 4., 7.], &[5., 6., 8., 9., 10.]), 8. / 252.));
        // Runs fully mixed, or all the same, say nothing.
        assert!(close(chance(&[1., 4., 5., 8.], &[2., 3., 6., 7.]), 1.));
        assert!(close(chance(&[2., 2., 2., 2.], &[2., 2., 2., 2.]), 1.));
        assert!(close(chance(&[], &[1., 2.]), 1.));
    }

    #[test]
    fn the_chance_agrees_with_counting_every_deal_by_hand() {
        // Made-up runs from a fixed seed: uneven sizes, and values coarse
        // enough to tie, as peak memory does.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |upto: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % upto
        };
        for round in 0..300 {
            let sizes = (2 + next(5) as usize, 2 + next(5) as usize);
            let shift = next(4) as f64;
            let coarse = if round % 2 == 0 { 6 } else { 1000 };
            let first: Vec<f64> = (0..sizes.0).map(|_| next(coarse) as f64).collect();
            let second: Vec<f64> = (0..sizes.1).map(|_| next(coarse) as f64 + shift).collect();
            let (counted, by_hand) = (chance(&first, &second), chance_by_hand(&first, &second));
            assert!(close(counted, by_hand), "{first:?} {second:?}: {counted} and {by_hand}");
        }
        // The most runs a measurement makes still count out exactly.
        let low: Vec<f64> = (0..MOST_RUNS).map(|run| run as f64).collect();
        let high: Vec<f64> = (0..MOST_RUNS).map(|run| (run + MOST_RUNS) as f64).collect();
        // 2 of the 137,846,528,820 ways to deal forty places twenty and twenty.
        assert!((chance(&low, &high) * 137_846_528_820. - 2.).abs() < 1e-6);
    }

    #[test]
    fn a_difference_inside_the_spread_is_not_shown() {
        let before = [0.412, 0.398, 0.431, 0.405, 0.420];
        let faster = compare(&before, &[0.305, 0.300, 0.311, 0.298, 0.320]);
        assert_eq!(faster.verdict, Verdict::Less);
        assert!((faster.change.unwrap() + 0.2597).abs() < 0.001, "{faster:?}");
        let slower = compare(&before, &[0.505, 0.500, 0.511, 0.498, 0.520]);
        assert_eq!(slower.verdict, Verdict::More);
        // The middle moved by 2%, and the runs are mixed.
        let same = compare(&before, &[0.404, 0.415, 0.399, 0.425, 0.401]);
        assert_eq!(same.verdict, Verdict::NotShown);
        assert!(same.change.unwrap() < 0. && same.chance > 0.3, "{same:?}");
        // Nothing before, so no share of it to give.
        assert_eq!(compare(&[0., 0., 0., 0.], &[1., 1., 1., 1.]).change, None);
    }

    #[test]
    fn numbers_are_said_in_three_figures_or_so() {
        let said: Vec<String> = [0.00042, 0.00423, 0.0423, 0.412, 0.9996, 1.2449, 12.5, 104.4].iter().map(|seconds| time_text(*seconds)).collect();
        assert_eq!(said, ["0.42 ms", "4.23 ms", "42.3 ms", "412 ms", "1.00 s", "1.24 s", "12.50 s", "104 s"]);
        let megabyte = 1024. * 1024.;
        assert_eq!(memory_text(8.44 * megabyte), "8.4 MB");
        assert_eq!(memory_text(304. * megabyte), "304 MB");
        assert_eq!(memory_text(1814. * megabyte), "1.77 GB");
        assert_eq!((change_text(-0.2597), change_text(0.031), change_text(1.5)), ("26% less".to_string(), "3.1% more".to_string(), "150% more".to_string()));
        assert_eq!((odds_text(2. / 252.), odds_text(0.31), odds_text(0.5), odds_text(1.)), ("1 time in 126".to_string(), "1 time in 3".to_string(), "about half the time".to_string(), "nearly always".to_string()));
        assert_eq!((span_text(ms(1000)), span_text(ms(40_000)), span_text(ms(200_000)), span_text(ms(7_300_000))), ("1 second".to_string(), "40 seconds".to_string(), "3 minutes".to_string(), "2 hours".to_string()));
    }

    /// A stand-in for running commands: each costs what `costs` says, in
    /// milliseconds of time, and what was run is noted.
    fn pretend<'a>(ran: &'a mut Vec<String>, costs: impl Fn(&str, usize) -> (Option<i32>, u64) + 'a) -> impl FnMut(&str) -> io::Result<(Finished, Cost)> + 'a {
        move |command| {
            let nth = ran.iter().filter(|earlier| *earlier == command).count();
            ran.push(command.to_string());
            let (exit_code, time) = costs(command, nth);
            let finished = Finished { output: "said\n".to_string(), exit_code, timed_out: false };
            Ok((finished, Cost { time: ms(time), processor: ms(time / 2), memory: 5_000_000 }))
        }
    }

    #[test]
    fn commands_are_run_in_turn_after_a_run_that_is_not_counted() {
        let mut ran = Vec::new();
        let costs = |command: &str, nth: usize| match command {
            NOTHING => (Some(0), 40),
            // The first run of each is slow, as a first run is.
            "old" => (Some(0), if nth == 0 { 900 } else { 440 + nth as u64 }),
            _ => (Some(0), if nth == 0 { 900 } else { 340 + nth as u64 }),
        };
        let taken = take(&["new", "old"], 4, Duration::from_secs(600), pretend(&mut ran, costs)).unwrap();
        assert_eq!(ran.join(" "), ": : : : : new old new old new old new old new old");
        assert_eq!(taken.shell, Cost { time: ms(40), processor: ms(20), memory: 5_000_000 });
        // The shell's start is taken off, the first runs are left out.
        let times = |runs: &[Cost]| runs.iter().map(|run| run.time.as_millis()).collect::<Vec<_>>();
        assert_eq!(times(&taken.runs[0]), [301, 302, 303, 304]);
        assert_eq!(times(&taken.runs[1]), [401, 402, 403, 404]);
        assert_eq!(taken.runs[0][0].processor, ms(150));
        assert_eq!(taken.runs[0][0].memory, 5_000_000);
    }

    #[test]
    fn fewer_runs_are_made_when_time_is_short_and_none_when_it_is_too_short() {
        let costs = |command: &str, _: usize| (Some(0), if command == NOTHING { 0 } else { 60_000 });
        // Ten minutes: one run goes uncounted, nine fit, eight were asked for.
        let mut ran = Vec::new();
        let taken = take(&["build"], 8, Duration::from_secs(600), pretend(&mut ran, costs)).unwrap();
        assert_eq!((taken.runs[0].len(), taken.asked), (8, 8));
        // Six minutes: five fit after the first.
        let mut ran = Vec::new();
        let taken = take(&["build"], 8, Duration::from_secs(360), pretend(&mut ran, costs)).unwrap();
        assert_eq!((taken.runs[0].len(), taken.asked), (5, 8));
        // Four minutes: three, too few to show anything, so none are made.
        let mut ran = Vec::new();
        let refusal = take(&["build"], 8, Duration::from_secs(240), pretend(&mut ran, costs)).unwrap_err();
        assert!(refusal.starts_with("One run takes 60.00 s, so 4 runs, the fewest that can show anything, do not fit in the 4 minutes"), "{refusal}");
        assert_eq!(ran.iter().filter(|command| *command == "build").count(), 1);
    }

    #[test]
    fn a_run_that_fails_ends_the_measurement() {
        let mut ran = Vec::new();
        let costs = |command: &str, nth: usize| (if command == "flaky" && nth == 2 { Some(3) } else { Some(0) }, 10);
        let failure = take(&["flaky"], 5, Duration::from_secs(600), pretend(&mut ran, costs)).unwrap_err();
        assert_eq!(failure, "`flaky` failed with exit code 3, so there is nothing to measure. If that is how it ends when it works, put `; true` after it.\nsaid\n");
        assert_eq!(ran.iter().filter(|command| *command == "flaky").count(), 3);

        // Stopped by the user: killed, with no exit code.
        let mut ran = Vec::new();
        let stopped = take(&["long"], 5, Duration::from_secs(600), pretend(&mut ran, |command, _| (if command == "long" { None } else { Some(0) }, 10)));
        assert_eq!(stopped.unwrap_err(), "The measurement was stopped.");

        // A shell that fails even with nothing to run: the command's own
        // run says so, and nothing is taken off.
        let mut ran = Vec::new();
        let broken = take(&["any"], 5, Duration::from_secs(600), pretend(&mut ran, |_, _| (Some(127), 10)));
        assert!(broken.unwrap_err().starts_with("`any` failed with exit code 127"));
        assert_eq!(ran.join(" "), ": any");
    }

    fn measurement(command: &str, times: &[u64], taken: Instant) -> Measurement {
        let megabyte = 1024 * 1024;
        let runs = times.iter().map(|time| Cost { time: ms(*time), processor: ms(time - 10), memory: 84 * megabyte }).collect();
        Measurement { command: command.to_string(), runs, taken }
    }

    #[test]
    fn a_measurement_is_put_into_words() {
        let start = Instant::now();
        let shell = Cost { time: ms(41), processor: ms(30), memory: 0 };
        let before = measurement("./app big.json", &[412, 398, 431, 405, 420], start);
        let alone = report(&before, shell, 5, Against::Nothing);
        assert_eq!(alone.headline, "412 ms, the median of 5 runs");
        assert_eq!(alone.shown, "time       median 412 ms, from 398 ms to 431 ms\nprocessor  median 402 ms, from 388 ms to 421 ms\nmemory     median 84.0 MB, from 84.0 MB to 84.0 MB");
        assert_eq!(
            alone.told,
            format!("5 runs of: ./app big.json\nOne more run was made first and not counted. The shell's own start, 41.0 ms, is taken off the times.\n{}\n", alone.shown)
        );

        let after = measurement("./app big.json", &[305, 300, 311, 298, 320], start + Duration::from_secs(200));
        let faster = report(&after, shell, 5, Against::Earlier("before", &before));
        assert_eq!(faster.headline, "26% less time than \"before\"");
        assert_eq!(
            faster.shown,
            "time       412 ms → 305 ms, 26% less: shown (by chance 1 time in 126)\nprocessor  402 ms → 295 ms, 27% less: shown (by chance 1 time in 126)\nmemory     84.0 MB → 84.0 MB: no difference shown"
        );
        assert!(faster.told.contains("\nAgainst \"before\", 5 runs of: ./app big.json\nmeasured 3 minutes before:\ntime       412 ms → 305 ms"), "{}", faster.told);
        assert!(!faster.told.contains("state of the machine") && !faster.told.contains("Not shown means"));
    }

    #[test]
    fn what_makes_a_measurement_doubtful_is_said() {
        let start = Instant::now();
        let shell = Cost { time: ms(41), processor: ms(30), memory: 0 };
        let before = measurement("./app", &[412, 398, 431, 405, 420], start);

        // Inside the spread: no gain to report.
        let mixed = measurement("./app", &[404, 415, 399, 425, 401], start + Duration::from_secs(60));
        let same = report(&mixed, shell, 5, Against::Earlier("before", &before));
        assert_eq!(same.headline, "No difference in time from \"before\" shown");
        assert!(same.shown.starts_with("time       412 ms → 404 ms, 1.9% less: not shown (runs differ this much by chance about half the time)\n"), "{}", same.shown);
        assert!(same.told.contains("Not shown means the runs of the two overlap"));

        // Shown, but small and measured apart: it may be the machine.
        let a_little = measurement("./app", &[390, 392, 394, 396, 397], start + Duration::from_secs(600));
        let small = report(&a_little, shell, 5, Against::Earlier("before", &before));
        assert_eq!(small.headline, "4.4% less time than \"before\"");
        assert!(small.told.contains("The two were measured 10 minutes apart, and a difference in time this small can be the state of the machine"), "{}", small.told);
        // Run in turn, the same numbers stand.
        let in_turn = report(&a_little, shell, 5, Against::InTurn(&before));
        assert_eq!(in_turn.headline, "4.4% less time than the other");
        assert!(in_turn.told.contains("\nAgainst 5 runs of: ./app\nmade in turn with these, so the two saw the machine in the same state:\n"), "{}", in_turn.told);
        assert!(!in_turn.told.contains("state of the machine rather"));

        // Runs shorter than the shell's start, and fewer than asked for.
        let quick = measurement("true", &[12, 14, 11, 13], start);
        let rough = report(&quick, shell, 6, Against::Nothing);
        assert!(rough.told.contains("6 runs were asked for; 4 fit in the time one measurement may take.\n"));
        assert!(rough.told.contains("Each run is shorter than the start of the shell it runs in, so these times are rough."));
    }
}
