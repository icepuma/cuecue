//! Two-sided Myers search, with the same 50 steps per end as CUE's
//! golangorgx/tools/diff/lcs. Keep runs of matching characters so a large
//! change needs bounded search storage and leaves distant text untouched.
use std::ops::Range;
const LIMIT: usize = 50;
type Point = (usize, usize);

#[derive(Clone, Copy, Debug)]
struct Run {
    x: usize,
    y: usize,
    len: usize,
}

// Row d contains the furthest points reachable with d edits, indexed
// by the number of deletions. The reverse search counts from the end.
struct Search<'a, T> {
    a: &'a [T],
    b: &'a [T],
    reverse: bool,
    rows: Vec<Vec<Point>>,
}

impl<'a, T: Eq> Search<'a, T> {
    fn new(a: &'a [T], b: &'a [T], reverse: bool) -> Self {
        let mut s = Self {
            a,
            b,
            reverse,
            rows: Vec::new(),
        };
        s.rows.push(vec![s.extend(0, 0)]);
        s
    }
    fn extend(&self, mut x: usize, mut y: usize) -> Point {
        let at = |s: &[T], i| if self.reverse { s.len() - 1 - i } else { i };
        while x < self.a.len() && y < self.b.len() && self.a[at(self.a, x)] == self.b[at(self.b, y)]
        {
            x += 1;
            y += 1;
        }
        (x, y)
    }
    fn step(&mut self) {
        let prev = &self.rows[self.rows.len() - 1];
        let mut next = Vec::with_capacity(prev.len() + 1);
        for i in 0..=prev.len() {
            let (x, y) = if i > 0 && (i == prev.len() || prev[i - 1].0 >= prev[i].0) {
                let (x, y) = prev[i - 1];
                (x + 1, y)
            } else {
                let (x, y) = prev[i];
                (x, y + 1)
            };
            next.push(self.extend(x, y));
        }
        self.rows.push(next);
    }
    fn best(&self) -> usize {
        let mut best = 0;
        let mut score = None;
        for (i, &(x, y)) in self.rows[LIMIT].iter().enumerate() {
            if x <= self.a.len()
                && y <= self.b.len()
                && score.is_none_or(|s| x + y > s || (self.reverse && x + y == s))
            {
                score = Some(x + y);
                best = i;
            }
        }
        best
    }
    fn trace(&self, mut d: usize, mut i: usize) -> Vec<Run> {
        let mut runs = Vec::new();
        loop {
            let (x, y) = self.rows[d][i];
            let (start, delete) = if d == 0 {
                (0, false)
            } else {
                let prev = &self.rows[d - 1];
                let delete = i > 0
                    && (i == d
                        || prev[i - 1].0 + 1 > prev[i].0
                        || (!self.reverse && prev[i - 1].0 + 1 == prev[i].0));
                (if delete { prev[i - 1].0 + 1 } else { prev[i].0 }, delete)
            };
            let len = x - start;
            if len > 0 {
                let (x, y) = if self.reverse {
                    (self.a.len() - x, self.b.len() - y)
                } else {
                    (start, y - len)
                };
                runs.push(Run { x, y, len });
            }
            if d == 0 {
                break;
            }
            d -= 1;
            i -= usize::from(delete);
        }
        if !self.reverse {
            runs.reverse();
        }
        runs
    }
}

// Past the search bound the two traces may cross. Keep the longest
// common runs first, clipping each candidate against accepted runs.
fn reconcile(mut runs: Vec<Run>) -> Vec<Run> {
    // Ties matter when both traces match the same span.
    cuecue_eval::go_sort(&mut runs, |a, b| a.len > b.len);
    let mut kept: Vec<Run> = Vec::new();
    'outer: for mut r in runs {
        for p in &kept {
            if r.x <= p.x && r.y <= p.y {
                r.len = r.len.min(p.x - r.x).min(p.y - r.y);
            } else if r.x >= p.x && r.y >= p.y {
                let trim = (p.x + p.len)
                    .saturating_sub(r.x)
                    .max((p.y + p.len).saturating_sub(r.y));
                r.x += trim;
                r.y += trim;
                r.len = r.len.saturating_sub(trim);
            } else {
                continue 'outer;
            }
            if r.len == 0 {
                continue 'outer;
            }
        }
        kept.push(r);
    }
    kept.sort_by_key(|r| r.x);
    kept
}

fn matches<T: Eq>(old: &[T], new: &[T]) -> Vec<Run> {
    let mut front = Search::new(old, new, false);
    let mut back = Search::new(old, new, true);
    for distance in 0..2 * LIMIT {
        let df = front.rows.len() - 1;
        let db = back.rows.len() - 1;
        // A meeting point has the same diagonal in both searches.
        if let Some(twice) = (old.len() + distance).checked_sub(new.len())
            && twice % 2 == 0
        {
            let total = twice / 2;
            let mut first = None;
            for (forward, &(x, y)) in front.rows[df]
                .iter()
                .enumerate()
                .take(total + 1)
                .skip(total.saturating_sub(db))
            {
                let reverse = total - forward;

                let (rx, ry) = back.rows[db][reverse];
                if x + rx < old.len() {
                    continue;
                }
                first.get_or_insert((forward, reverse));
                if x + rx == old.len()
                    || rx == old.len()
                    || ry == new.len()
                    || x == old.len()
                    || y == new.len()
                {
                    first = Some((forward, reverse));
                    break;
                }
            }
            if let Some((forward, reverse)) = first {
                let (x, y) = front.rows[df][forward];
                let (rx, ry) = back.rows[db][reverse];
                let mut left = front.trace(df, forward);
                let mut right = back.trace(db, reverse);
                // When the two matching runs overlap, prefer an edit
                // immediately before the start of the reverse run.
                if x + rx > old.len() {
                    let start_x = old.len() - rx;
                    let start_y = new.len() - ry;
                    if forward > 0 && front.rows[df - 1][forward - 1].0 + 1 == start_x {
                        left = front.trace(df - 1, forward - 1);
                    } else if forward < df && front.rows[df - 1][forward].0 == start_x {
                        left = front.trace(df - 1, forward);
                    } else if start_x == 0 || start_y == 0 {
                        return right;
                    } else if x == old.len() || y == new.len() {
                        return left;
                    } else if reverse > 0 && back.rows[db - 1][reverse - 1].0 + x + 1 == old.len() {
                        right = back.trace(db - 1, reverse - 1);
                    } else if reverse < db && back.rows[db - 1][reverse].0 + x == old.len() {
                        right = back.trace(db - 1, reverse);
                    } else {
                        left = prefix(&old[..start_x], &new[..start_y]);
                    }
                }
                left.extend(right);
                return left;
            }
        }
        if df == db {
            front.step();
        } else {
            back.step();
        }
    }
    let mut runs = front.trace(LIMIT, front.best());
    runs.extend(back.trace(LIMIT, back.best()));
    reconcile(runs)
}

fn prefix<T: Eq>(a: &[T], b: &[T]) -> Vec<Run> {
    let mut s = Search::new(a, b, false);
    for d in 0..=LIMIT {
        if let Some(i) = s.rows[d].iter().position(|&p| p == (a.len(), b.len())) {
            return s.trace(d, i);
        }
        if d < LIMIT {
            s.step();
        }
    }
    s.trace(LIMIT, s.best())
}

/// Return non-overlapping source byte ranges and their replacements,
/// in source order. Each boundary is a UTF-8 character boundary.
pub fn text_edits<'a>(src: &str, new: &'a str) -> Vec<(Range<usize>, &'a str)> {
    if src == new {
        return Vec::new();
    }
    let ascii = src.is_ascii() && new.is_ascii();
    let runs = if ascii {
        matches(src.as_bytes(), new.as_bytes())
    } else {
        matches(
            &src.chars().collect::<Vec<_>>(),
            &new.chars().collect::<Vec<_>>(),
        )
    };
    let mut edits = Vec::new();
    let mut x = 0;
    let mut y = 0;
    let mut old = 0;
    let mut fresh = 0;
    let advance = |s: &str, at: usize, n: usize| {
        if ascii {
            at + n
        } else {
            at + s[at..].chars().take(n).map(char::len_utf8).sum::<usize>()
        }
    };
    for r in runs {
        let end = advance(src, old, r.x - x);
        let next = advance(new, fresh, r.y - y);
        if old != end || fresh != next {
            edits.push((old..end, &new[fresh..next]));
        }
        old = advance(src, end, r.len);
        fresh = next + (old - end);
        x = r.x + r.len;
        y = r.y + r.len;
    }
    if old != src.len() || fresh != new.len() {
        edits.push((old..src.len(), &new[fresh..]));
    }
    edits
}

#[cfg(test)]
mod tests {
    use super::text_edits;

    #[test]
    fn large_overlapping_traces() {
        let old = "aab".repeat(45);
        let new = "ab".repeat(10);
        let edits = text_edits(&old, &new);
        assert_eq!(edits[0], (0..106, ""));
        assert_eq!(edits.len(), 10);
        for (i, edit) in edits[1..].iter().enumerate() {
            assert_eq!(edit, &(108 + 3 * i..109 + 3 * i, ""));
        }
    }

    #[test]
    fn unicode_edits_apply_in_reverse() {
        for (a, b) in [
            ("🌍x:1\n世界:2", "🌍x: 1\n世界: 2"),
            ("", "🌍"),
            ("α", ""),
            ("ααβ", "ββα"),
            ("a\r\nb", "a\nb"),
        ] {
            let mut s = a.to_owned();
            for (r, replace) in text_edits(a, b).into_iter().rev() {
                s.replace_range(r, replace);
            }
            assert_eq!(s, b);
        }
    }
}
