//! Match the ordering of ties in Go's slices.SortFunc (src/slices/zsortanyfunc.go).
//! Trim and diagnostic deduplication both keep the first entry among ties.

/// Sort in the same order as Go, including entries that compare equal.
pub fn sort<T>(xs: &mut [T], less: impl Fn(&T, &T) -> bool) {
    pdq(xs, 0, xs.len(), xs.len().bit_width(), &less);
}

fn pdq<T>(
    xs: &mut [T],
    mut start: usize,
    mut end: usize,
    mut limit: u32,
    less: &impl Fn(&T, &T) -> bool,
) {
    let mut balanced = true;
    let mut partitioned = true;
    while end - start > 12 {
        let n = end - start;
        if limit == 0 {
            heap_sort(&mut xs[start..end], less);
            return;
        }
        if !balanced {
            let mut random = n as u64;
            let center = start + 2 * (n / 4);
            for i in center - 1..=center + 1 {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let mask = usize::MAX >> n.leading_zeros();
                let offset = usize::try_from(random & mask as u64).unwrap_or_default();
                xs.swap(i, start + offset % n);
            }
            limit -= 1;
        }
        let (mut pivot, swaps) = choose(&xs[start..end], less);
        if swaps == 12 {
            xs[start..end].reverse();
            pivot = n - 1 - pivot;
        }
        if balanced
            && partitioned
            && matches!(swaps, 0 | 12)
            && partial_insertion(xs, start, end, less)
        {
            return;
        }
        let equal = start > 0 && !less(&xs[start - 1], &xs[start + pivot]);
        xs.swap(start, start + pivot);
        let mut left = start + 1;
        let mut right = end - 1;
        let belongs_left = |x: &T, p: &T| if equal { !less(p, x) } else { less(x, p) };
        let mut moved = false;
        loop {
            while left <= right && belongs_left(&xs[left], &xs[start]) {
                left += 1;
            }
            while left <= right && !belongs_left(&xs[right], &xs[start]) {
                right -= 1;
            }
            if left > right {
                break;
            }
            xs.swap(left, right);
            moved = true;
            left += 1;
            right -= 1;
        }
        if equal {
            start = left;
            continue;
        }
        partitioned = !moved;
        xs.swap(start, right);
        if right - start < end - right {
            balanced = right - start >= n / 8;
            pdq(xs, start, right, limit, less);
            start = right + 1;
        } else {
            balanced = end - right >= n / 8;
            pdq(xs, right + 1, end, limit, less);
            end = right;
        }
    }
    for i in start + 1..end {
        for j in (start + 1..=i).rev() {
            if !less(&xs[j], &xs[j - 1]) {
                break;
            }
            xs.swap(j, j - 1);
        }
    }
}

fn choose<T>(xs: &[T], less: &impl Fn(&T, &T) -> bool) -> (usize, usize) {
    let mut swaps = 0;
    let mut median = |mut indices: [usize; 3]| {
        for i in [0, 1, 0] {
            if less(&xs[indices[i + 1]], &xs[indices[i]]) {
                indices.swap(i, i + 1);
                swaps += 1;
            }
        }
        indices[1]
    };
    let q = xs.len() / 4;
    let mut points = [q, q * 2, q * 3];
    if xs.len() >= 50 {
        points = points.map(|i| median([i - 1, i, i + 1]));
    }
    (median(points), swaps)
}

fn partial_insertion<T>(
    xs: &mut [T],
    start: usize,
    end: usize,
    less: &impl Fn(&T, &T) -> bool,
) -> bool {
    let mut i = start + 1;
    for _ in 0..5 {
        while i < end && !less(&xs[i], &xs[i - 1]) {
            i += 1;
        }
        if i == end {
            return true;
        }
        if end - start < 50 {
            return false;
        }
        xs.swap(i, i - 1);
        if i - start >= 2 {
            for j in (1..i).rev() {
                if !less(&xs[j], &xs[j - 1]) {
                    break;
                }
                xs.swap(j, j - 1);
            }
        }
        for j in i + 1..end {
            if !less(&xs[j], &xs[j - 1]) {
                break;
            }
            xs.swap(j, j - 1);
        }
    }
    false
}

fn heap_sort<T>(xs: &mut [T], less: &impl Fn(&T, &T) -> bool) {
    let sift = |xs: &mut [T], mut i: usize| {
        while 2 * i + 1 < xs.len() {
            let mut child = 2 * i + 1;
            if child + 1 < xs.len() && less(&xs[child], &xs[child + 1]) {
                child += 1;
            }
            if !less(&xs[i], &xs[child]) {
                break;
            }
            xs.swap(i, child);
            i = child;
        }
    };
    for i in (0..xs.len() / 2).rev() {
        sift(xs, i);
    }
    for i in (1..xs.len()).rev() {
        xs.swap(0, i);
        sift(&mut xs[..i], 0);
    }
}

#[test]
fn go_tie_order() {
    for (n, want) in [
        (13, [5, 10, 0, 8, 3, 6, 1, 11, 4, 9, 7, 2, 12]),
        (27, [25, 20, 5, 0, 15, 10, 13, 23, 3, 18, 8, 6, 21]),
        (64, [45, 35, 60, 25, 30, 5, 55, 20, 40, 50, 10, 15, 0]),
        (
            200,
            [40, 140, 5, 190, 185, 10, 85, 75, 90, 95, 70, 100, 180],
        ),
    ] {
        let mut ids: Vec<_> = (0..n).collect();
        sort(&mut ids, |a, b| (a * 7) % 5 < (b * 7) % 5);
        assert_eq!(ids[..13], want);
        assert!(ids.is_sorted_by_key(|x| (x * 7) % 5));
    }
}
