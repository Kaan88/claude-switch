//! A line diff for the Files panel's turn diff (roadmap M3 S4): unified format with three lines of
//! context, as OpenCode's `/diff` gives it. The common start and end are taken off first; what is
//! left is matched by longest common subsequence, or shown as replaced whole when it is too big
//! for that.

/// Past this many line pairs, the changed middle is shown as removed and added whole.
const MAX_CELLS: usize = 4_000_000;
const CONTEXT: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Same,
    Del,
    Add,
}

/// The patch from `old` to `new`, with its added and removed line counts.
pub fn unified(old: &str, new: &str) -> (String, usize, usize) {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let ops = script(&a, &b);
    let additions = ops.iter().filter(|o| o.0 == Op::Add).count();
    let deletions = ops.iter().filter(|o| o.0 == Op::Del).count();
    (hunks(&ops, &a, &b), additions, deletions)
}

/// The edit script: each op with its index in `a` (Same, Del) or `b` (Add).
fn script(a: &[&str], b: &[&str]) -> Vec<(Op, usize)> {
    let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (am, bm) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let mut ops: Vec<(Op, usize)> = (0..pre).map(|i| (Op::Same, i)).collect();
    if am.len().saturating_mul(bm.len()) > MAX_CELLS {
        ops.extend((0..am.len()).map(|i| (Op::Del, pre + i)));
        ops.extend((0..bm.len()).map(|j| (Op::Add, pre + j)));
    } else {
        // lcs[i][j]: the longest common subsequence of am[i..] and bm[j..].
        let w = bm.len() + 1;
        let mut lcs = vec![0u32; (am.len() + 1) * w];
        for i in (0..am.len()).rev() {
            for j in (0..bm.len()).rev() {
                lcs[i * w + j] = if am[i] == bm[j] {
                    lcs[(i + 1) * w + j + 1] + 1
                } else {
                    lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < am.len() || j < bm.len() {
            if i < am.len() && j < bm.len() && am[i] == bm[j] {
                ops.push((Op::Same, pre + i));
                i += 1;
                j += 1;
            } else if i < am.len() && (j == bm.len() || lcs[(i + 1) * w + j] >= lcs[i * w + j + 1]) {
                ops.push((Op::Del, pre + i));
                i += 1;
            } else {
                ops.push((Op::Add, pre + j));
                j += 1;
            }
        }
    }
    ops.extend((0..suf).map(|k| (Op::Same, a.len() - suf + k)));
    ops
}

fn hunks(ops: &[(Op, usize)], a: &[&str], b: &[&str]) -> String {
    // Each op's line number in a and b before it (0-based).
    let mut at = Vec::with_capacity(ops.len());
    let (mut x, mut y) = (0usize, 0usize);
    for &(op, _) in ops {
        at.push((x, y));
        match op {
            Op::Same => {
                x += 1;
                y += 1;
            }
            Op::Del => x += 1,
            Op::Add => y += 1,
        }
    }
    let changed: Vec<usize> = (0..ops.len()).filter(|&k| ops[k].0 != Op::Same).collect();
    let mut out = String::new();
    let mut k = 0;
    while k < changed.len() {
        let start = changed[k].saturating_sub(CONTEXT);
        let mut end = changed[k];
        while k < changed.len() && changed[k] <= end + 2 * CONTEXT + 1 {
            end = changed[k];
            k += 1;
        }
        let end = (end + CONTEXT + 1).min(ops.len());
        let span = &ops[start..end];
        let olen = span.iter().filter(|o| o.0 != Op::Add).count();
        let nlen = span.iter().filter(|o| o.0 != Op::Del).count();
        let (ox, ny) = at[start];
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            if olen == 0 { ox } else { ox + 1 },
            olen,
            if nlen == 0 { ny } else { ny + 1 },
            nlen
        ));
        for &(op, i) in span {
            let (mark, line) = match op {
                Op::Same => (' ', a[i]),
                Op::Del => ('-', a[i]),
                Op::Add => ('+', b[i]),
            };
            out.push(mark);
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_line_in_the_middle_has_its_context() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
        let new = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n";
        let (patch, add, del) = unified(old, new);
        assert_eq!((add, del), (1, 1));
        assert_eq!(patch, "@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n");
    }

    #[test]
    fn a_new_file_and_a_removed_one_are_all_added_or_removed() {
        assert_eq!(unified("", "a\nb\n"), ("@@ -0,0 +1,2 @@\n+a\n+b\n".to_owned(), 2, 0));
        assert_eq!(unified("a\n", ""), ("@@ -1,1 +0,0 @@\n-a\n".to_owned(), 0, 1));
        assert_eq!(unified("same\n", "same\n"), (String::new(), 0, 0));
    }

    #[test]
    fn far_apart_changes_are_two_hunks_and_near_ones_one() {
        let old: String = (1..=30).map(|i| format!("{i}\n")).collect();
        let new = old.replace("\n2\n", "\ntwo\n").replace("\n28\n", "\ntwenty-eight\n");
        let (patch, add, del) = unified(&old, &new);
        assert_eq!((add, del), (2, 2));
        assert_eq!(patch.matches("@@ -").count(), 2, "{patch}");
        let near = old.replace("\n5\n", "\nfive\n").replace("\n9\n", "\nnine\n");
        assert_eq!(unified(&old, &near).0.matches("@@ -").count(), 1);
    }
}
