//! The lanes of a branch graph: where each commit's dot goes, and which
//! lines pass by it, come down into it and go on from it, given the commits
//! the latest first, each after every commit that has it as a parent.

/// What one row of the graph draws. Lanes are numbered from the left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// The lane of the commit's dot.
    pub lane: usize,
    /// Lanes whose line passes the row by, top to bottom.
    pub through: Vec<usize>,
    /// Lanes whose line comes down from the top of the row into the dot:
    /// the commits above whose parent this is.
    pub into: Vec<usize>,
    /// Lanes a line goes to from the dot, down to the bottom of the row:
    /// one for each parent.
    pub out: Vec<usize>,
}

impl Row {
    /// How many lanes this row reaches across.
    pub fn width(&self) -> usize {
        let widest = self.through.iter().chain(&self.into).chain(&self.out).copied().max().unwrap_or(0);
        widest.max(self.lane) + 1
    }
}

/// The rows of the graph of `commits`, each given as its id and its
/// parents' ids, the first parent first. A parent that is not among the
/// commits (the list was cut short) still gets its line, down to the end.
pub fn layout<'a>(commits: impl IntoIterator<Item = (&'a str, &'a [String])>) -> Vec<Row> {
    // The commit each lane is waiting for, if any.
    let mut lanes: Vec<Option<&str>> = Vec::new();
    let mut rows = Vec::new();
    for (id, parents) in commits {
        let waiting: Vec<usize> = (0..lanes.len()).filter(|lane| lanes[*lane] == Some(id)).collect();
        // A commit no line waits for begins a branch: it takes the first
        // free lane.
        let lane = match waiting.first() {
            Some(lane) => *lane,
            None => free_lane(&mut lanes),
        };
        for waited in &waiting {
            lanes[*waited] = None;
        }
        let through: Vec<usize> = (0..lanes.len()).filter(|other| lanes[*other].is_some()).collect();

        // The first parent goes on in the commit's lane; each other parent
        // joins the lane already waiting for it, or a new one.
        let mut out = Vec::new();
        for (index, parent) in parents.iter().enumerate() {
            let parent = parent.as_str();
            let goes_to = match lanes.iter().position(|waiting| *waiting == Some(parent)) {
                Some(waiting) => waiting,
                None if index == 0 => {
                    lanes[lane] = Some(parent);
                    lane
                }
                None => {
                    let free = free_lane(&mut lanes);
                    lanes[free] = Some(parent);
                    free
                }
            };
            if !out.contains(&goes_to) {
                out.push(goes_to);
            }
        }
        // Lanes left empty at the right end are given back.
        while lanes.last() == Some(&None) {
            lanes.pop();
        }
        rows.push(Row { lane, through, into: waiting, out });
    }
    rows
}

/// The first lane no line is in, made if there is none.
fn free_lane(lanes: &mut Vec<Option<&str>>) -> usize {
    match lanes.iter().position(Option::is_none) {
        Some(free) => free,
        None => {
            lanes.push(None);
            lanes.len() - 1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of commits written as "id:parent,parent".
    fn rows(commits: &[&str]) -> Vec<Row> {
        let parsed: Vec<(String, Vec<String>)> = commits
            .iter()
            .map(|commit| {
                let (id, parents) = commit.split_once(':').unwrap_or((commit, ""));
                (id.to_string(), parents.split(',').filter(|parent| !parent.is_empty()).map(str::to_string).collect())
            })
            .collect();
        layout(parsed.iter().map(|(id, parents)| (id.as_str(), parents.as_slice())))
    }

    fn row(lane: usize, through: &[usize], into: &[usize], out: &[usize]) -> Row {
        Row { lane, through: through.to_vec(), into: into.to_vec(), out: out.to_vec() }
    }

    #[test]
    fn a_line_of_commits_is_one_lane() {
        assert_eq!(rows(&["c:b", "b:a", "a"]), [row(0, &[], &[], &[0]), row(0, &[], &[0], &[0]), row(0, &[], &[0], &[])]);
    }

    #[test]
    fn a_branch_and_its_merge_take_a_second_lane_and_give_it_back() {
        // m merges f into the line; f branched from a.
        //   m
        //   |\
        //   b f
        //   |/
        //   a
        let laid = rows(&["m:b,f", "b:a", "f:a", "a"]);
        assert_eq!(laid[0], row(0, &[], &[], &[0, 1]));
        assert_eq!(laid[1], row(0, &[1], &[0], &[0]));
        // f's line comes down its own lane and goes on to a, which the
        // first lane already waits for.
        assert_eq!(laid[2], row(1, &[0], &[1], &[0]));
        assert_eq!(laid[3], row(0, &[], &[0], &[]));
        assert!(laid.iter().all(|row| row.width() <= 2));
    }

    #[test]
    fn branches_that_are_not_merged_each_keep_a_lane_down_to_where_they_part() {
        // Two tips, x and y, both from a; z is the tip of a branch from b.
        let laid = rows(&["x:b", "y:a", "z:b", "b:a", "a"]);
        assert_eq!(laid[0], row(0, &[], &[], &[0]));
        // y begins in a lane of its own.
        assert_eq!(laid[1], row(1, &[0], &[], &[1]));
        // z waits for b too, so it joins the line of x.
        assert_eq!(laid[2], row(2, &[0, 1], &[], &[0]));
        assert_eq!(laid[3], row(0, &[1], &[0], &[1]));
        assert_eq!(laid[4], row(1, &[], &[1], &[]));
    }

    #[test]
    fn an_octopus_merge_has_a_line_to_each_parent() {
        let laid = rows(&["m:a,b,c", "a", "b", "c"]);
        assert_eq!(laid[0], row(0, &[], &[], &[0, 1, 2]));
        assert_eq!(laid[1], row(0, &[1, 2], &[0], &[]));
        // Each parent ends its own lane.
        assert_eq!(laid[2], row(1, &[2], &[1], &[]));
        assert_eq!(laid[3], row(2, &[], &[2], &[]));
    }

    #[test]
    fn a_parent_that_was_cut_off_keeps_its_line_to_the_end() {
        let laid = rows(&["c:b", "b:a"]);
        assert_eq!(laid[1], row(0, &[], &[0], &[0]));
        assert_eq!(laid[1].width(), 1);
    }
}
