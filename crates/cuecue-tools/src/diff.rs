//! Go's `internal/diff`: compares two values and prints the differences.

use cuecue::{Context, Kind, PrintOptions, Value};

/// Go's `diff.Kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffKind {
    Identity,
    UniqueX,
    UniqueY,
    Modified,
}

/// Go's `diff.Profile`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Profile {
    /// Compare defaults and concrete values only (Go's `Final`).
    pub concrete: bool,
    pub skip_hidden: bool,
}

/// Go's `diff.Final`.
pub const FINAL: Profile = Profile {
    concrete: true,
    skip_hidden: false,
};

/// A selector of a field or list element (Go's `cue.Selector`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sel {
    /// Go's `Selector.String`: `a`, `"a b"`, `a?`, `#A`, or a list index.
    pub text: String,
    pub index: Option<usize>,
    pub definition: bool,
    /// `?` or `!`, `""` for none (Go's `ConstraintType`).
    pub constraint: &'static str,
}

/// Go's `diff.Edit`.
#[derive(Clone, Debug)]
pub struct Edit {
    pub kind: DiffKind,
    pub xsel: Option<Sel>,
    pub ysel: Option<Sel>,
    pub sub: Option<Box<EditScript>>,
}

/// Go's `diff.EditScript`.
#[derive(Clone, Debug)]
pub struct EditScript {
    pub x: Value,
    pub y: Value,
    pub edits: Vec<Edit>,
}

struct Differ<'c> {
    ctx: &'c mut Context,
    cfg: Profile,
}

impl Profile {
    /// Go's `Profile.Diff`.
    pub fn diff(&self, ctx: &mut Context, x: Value, y: Value) -> (DiffKind, Option<EditScript>) {
        let mut d = Differ { ctx, cfg: *self };
        let (k, es) = d.diff_value(x, y);
        if k == DiffKind::Modified && es.is_none() {
            return (
                k,
                Some(EditScript {
                    x,
                    y,
                    edits: Vec::new(),
                }),
            );
        }
        (k, es)
    }
}

fn fields(ctx: &mut Context, v: Value, skip_hidden: bool) -> Vec<(Sel, Value)> {
    let list = ctx.list_info(v).is_some();
    ctx.fields(v)
        .into_iter()
        .enumerate()
        .filter(|(_, f)| !(skip_hidden && f.is_hidden()))
        .map(|(i, f)| {
            let constraint = if f.optional {
                "?"
            } else if f.required {
                "!"
            } else {
                ""
            };
            let sel = Sel {
                text: if list {
                    i.to_string()
                } else {
                    format!("{}{constraint}", f.selector)
                },
                index: list.then_some(i),
                definition: f.is_definition(),
                constraint,
            };
            (sel, f.value)
        })
        .collect()
}

impl Differ<'_> {
    fn default_of(&mut self, v: Value) -> Value {
        self.ctx.default(v).unwrap_or(v)
    }

    fn diff_value(&mut self, mut x: Value, mut y: Value) -> (DiffKind, Option<EditScript>) {
        if self.cfg.concrete {
            x = self.default_of(x);
            y = self.default_of(y);
        }
        if self.ctx.incomplete_kind(x) != self.ctx.incomplete_kind(y) {
            return (DiffKind::Modified, None);
        }
        let (xk, yk) = (self.ctx.kind(x), self.ctx.kind(y));
        let (xc, yc) = (xk != Kind::BOTTOM, yk != Kind::BOTTOM);
        if xc != yc {
            return (DiffKind::Modified, None);
        }
        if xc && yc {
            if xk == Kind::STRUCT {
                return self.diff_struct(x, y);
            }
            if xk == Kind::LIST {
                return self.diff_list(x, y);
            }
        }
        if self.cfg.concrete {
            return (DiffKind::Identity, None);
        }
        if !self.ctx.equals(x, y) {
            return (DiffKind::Modified, None);
        }
        (DiffKind::Identity, None)
    }

    fn diff_struct(&mut self, x: Value, y: Value) -> (DiffKind, Option<EditScript>) {
        let xf = fields(self.ctx, x, self.cfg.skip_hidden);
        let yf = fields(self.ctx, y, self.cfg.skip_hidden);
        let key = |s: &Sel| (s.text.trim_end_matches(['?', '!']).to_owned(), s.constraint);
        let in_x = |s: &Sel| xf.iter().any(|(t, _)| key(t) == key(s));
        // Go's yMap: 1-based position, 0 once consumed.
        let mut ymap: Vec<usize> = (1..=yf.len()).collect();
        let ypos = |ymap: &[usize], s: &Sel| {
            yf.iter()
                .position(|(t, _)| key(t) == key(s))
                .map_or(0, |i| ymap[i])
        };
        let mut edits = Vec::new();
        let mut differs = false;
        let (mut xi, mut yi) = (0, 0);
        while xi < xf.len() || yi < yf.len() {
            while xi < xf.len() {
                if ypos(&ymap, &xf[xi].0) > 0 {
                    break;
                }
                edits.push(Edit {
                    kind: DiffKind::UniqueX,
                    xsel: Some(xf[xi].0.clone()),
                    ysel: None,
                    sub: None,
                });
                differs = true;
                xi += 1;
            }
            while yi < yf.len() {
                if ymap[yi] == 0 {
                    yi += 1;
                    continue;
                }
                if in_x(&yf[yi].0) {
                    break;
                }
                ymap[yi] = 0;
                edits.push(Edit {
                    kind: DiffKind::UniqueY,
                    xsel: None,
                    ysel: Some(yf[yi].0.clone()),
                    sub: None,
                });
                differs = true;
                yi += 1;
            }
            while xi < xf.len() {
                let yp = ypos(&ymap, &xf[xi].0);
                if yp == 0 {
                    break;
                }
                ymap[yp - 1] = 0;
                let (xs, xv) = xf[xi].clone();
                let (ys, yv) = yf[yp - 1].clone();
                let (kind, script) =
                    if xs.definition != ys.definition || xs.constraint != ys.constraint {
                        (DiffKind::Modified, None)
                    } else {
                        self.diff_value(xv, yv)
                    };
                edits.push(Edit {
                    kind,
                    xsel: Some(xs),
                    ysel: Some(ys),
                    sub: script.map(Box::new),
                });
                differs = differs || kind != DiffKind::Identity;
                xi += 1;
            }
        }
        if !differs {
            return (DiffKind::Identity, None);
        }
        (DiffKind::Modified, Some(EditScript { x, y, edits }))
    }

    fn diff_list(&mut self, x: Value, y: Value) -> (DiffKind, Option<EditScript>) {
        let xs: Vec<Value> = self.ctx.fields(x).into_iter().map(|f| f.value).collect();
        let ys: Vec<Value> = self.ctx.fields(y).into_iter().map(|f| f.value).collect();
        let edits = self.myers_edits(&xs, &ys);
        let edits = self.merge_adjacent_edits(&edits, &xs, &ys);
        if edits.iter().any(|e| e.kind != DiffKind::Identity) {
            return (DiffKind::Modified, Some(EditScript { x, y, edits }));
        }
        (DiffKind::Identity, None)
    }

    /// Go's `myersEdits`. Diagonals are signed; every index stays within the list lengths.
    #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
    fn myers_edits(&mut self, xs: &[Value], ys: &[Value]) -> Vec<Edit> {
        let (nx, ny) = (xs.len(), ys.len());
        if nx == 0 && ny == 0 {
            return Vec::new();
        }
        let idx = |i: usize| Sel {
            text: i.to_string(),
            index: Some(i),
            definition: false,
            constraint: "",
        };
        let edit = |kind, x: Option<usize>, y: Option<usize>| Edit {
            kind,
            xsel: x.map(idx),
            ysel: y.map(idx),
            sub: None,
        };
        let maxd = (nx + ny) as isize;
        let off = maxd;
        let at = |k: isize| (k + off) as usize;
        let mut v = vec![0isize; (2 * maxd + 1) as usize];
        let mut trace: Vec<Vec<isize>> = Vec::new();
        let mut finald = -1isize;
        'outer: for d in 0..=maxd {
            trace.push(v.clone());
            let mut k = -d;
            while k <= d {
                let mut x = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
                    v[at(k + 1)]
                } else {
                    v[at(k - 1)] + 1
                };
                let mut y = x - k;
                while (x as usize) < nx
                    && y >= 0
                    && (y as usize) < ny
                    && self.ctx.equals(xs[x as usize], ys[y as usize])
                {
                    x += 1;
                    y += 1;
                }
                v[at(k)] = x;
                if x as usize == nx && y >= 0 && y as usize == ny {
                    finald = d;
                    break 'outer;
                }
                k += 2;
            }
        }
        let mut edits = Vec::new();
        if finald < 0 {
            edits.extend((0..nx).map(|i| edit(DiffKind::UniqueX, Some(i), None)));
            edits.extend((0..ny).map(|j| edit(DiffKind::UniqueY, None, Some(j))));
            return edits;
        }
        let (mut x, mut y) = (nx as isize, ny as isize);
        for d in (1..=finald).rev() {
            let v = &trace[d as usize];
            let k = x - y;
            let prevk = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
                k + 1
            } else {
                k - 1
            };
            let prevx = v[at(prevk)];
            let prevy = prevx - prevk;
            while x > prevx && y > prevy {
                x -= 1;
                y -= 1;
                edits.push(edit(DiffKind::Identity, Some(x as usize), Some(y as usize)));
            }
            if prevk == k + 1 {
                y -= 1;
                edits.push(edit(DiffKind::UniqueY, None, Some(y as usize)));
            } else {
                x -= 1;
                edits.push(edit(DiffKind::UniqueX, Some(x as usize), None));
            }
        }
        while x > 0 && y > 0 {
            x -= 1;
            y -= 1;
            edits.push(edit(DiffKind::Identity, Some(x as usize), Some(y as usize)));
        }
        edits.reverse();
        edits
    }

    fn merge_adjacent_edits(&mut self, edits: &[Edit], xs: &[Value], ys: &[Value]) -> Vec<Edit> {
        let mut out = Vec::with_capacity(edits.len());
        let mut i = 0;
        while i < edits.len() {
            if edits[i].kind != DiffKind::UniqueX {
                out.push(edits[i].clone());
                i += 1;
                continue;
            }
            let xstart = i;
            while i < edits.len() && edits[i].kind == DiffKind::UniqueX {
                i += 1;
            }
            let xend = i;
            let ystart = i;
            while i < edits.len() && edits[i].kind == DiffKind::UniqueY {
                i += 1;
            }
            let yend = i;
            let (mut xi, mut yi) = (xstart, ystart);
            while xi < xend && yi < yend {
                let (xe, ye) = (edits[xi].clone(), edits[yi].clone());
                let xv = xs[xe.xsel.as_ref().and_then(|s| s.index).unwrap_or(0)];
                let yv = ys[ye.ysel.as_ref().and_then(|s| s.index).unwrap_or(0)];
                if self.ctx.incomplete_kind(xv) == self.ctx.incomplete_kind(yv) {
                    let (kind, script) = self.diff_value(xv, yv);
                    out.push(Edit {
                        kind,
                        xsel: xe.xsel,
                        ysel: ye.ysel,
                        sub: script.map(Box::new),
                    });
                } else {
                    out.push(xe);
                    out.push(ye);
                }
                xi += 1;
                yi += 1;
            }
            out.extend_from_slice(&edits[xi..xend]);
            out.extend_from_slice(&edits[yi..yend]);
        }
        out
    }
}

/// Go's `diff.Print`.
pub fn print(ctx: &mut Context, es: &EditScript) -> String {
    let mut p = Printer {
        ctx,
        out: String::new(),
        context: 2,
        margin: 2,
        indent: 0,
        prefix: "",
        has_prefix: false,
        has_print: false,
    };
    p.script(es);
    p.out
}

struct Printer<'c> {
    ctx: &'c mut Context,
    out: String,
    context: usize,
    margin: usize,
    indent: usize,
    prefix: &'static str,
    has_prefix: bool,
    has_print: bool,
}

impl Printer<'_> {
    fn write_raw(&mut self, b: &str) {
        if b.is_empty() {
            return;
        }
        if !self.has_prefix {
            self.out.push_str(self.prefix);
            self.has_prefix = true;
        }
        if !self.has_print {
            let n = (self.indent + self.margin).saturating_sub(self.prefix.len());
            self.out.push_str(&" ".repeat(n));
            self.has_print = true;
        }
        self.out.push_str(b);
    }

    fn write(&mut self, s: &str) {
        let mut parts = s.split('\n').peekable();
        while let Some(part) = parts.next() {
            self.write_raw(part);
            if parts.peek().is_some() {
                self.out.push('\n');
                self.has_prefix = false;
                self.has_print = false;
            }
        }
    }

    fn script(&mut self, e: &EditScript) {
        let k = self.ctx.kind(e.x);
        if k == Kind::STRUCT {
            self.print_struct(e);
        } else if k == Kind::LIST {
            self.print_list(e);
        } else {
            self.print_elem("-", e.x);
            self.print_elem("+", e.y);
        }
    }

    fn find_run(&self, es: &EditScript, mut i: usize) -> (usize, usize) {
        let last_end = i;
        while i < es.edits.len() && es.edits[i].kind == DiffKind::Identity {
            i += 1;
        }
        let mut start = i;
        let mut include = self.context;
        while i < es.edits.len() {
            if es.edits[i].kind != DiffKind::Identity {
                include = self.context + 1;
                i += 1;
                continue;
            }
            include -= 1;
            if include == 0 {
                break;
            }
            i += 1;
        }
        if i > start {
            start = start.saturating_sub(self.context).max(last_end);
        }
        (start, i)
    }

    fn print_struct(&mut self, es: &EditScript) {
        self.write("{\n");
        self.indent += 4;
        let mut i = 0;
        while i < es.edits.len() {
            let last_end = i;
            let start;
            (start, i) = self.find_run(es, i);
            self.print_skipped(start - last_end);
            self.print_field_run(es, start, i);
        }
        self.print_skipped(es.edits.len() - i);
        self.indent -= 4;
        self.write("}\n");
    }

    fn print_list(&mut self, es: &EditScript) {
        self.write("[\n");
        self.indent += 4;
        let xs: Vec<Value> = self.ctx.fields(es.x).into_iter().map(|f| f.value).collect();
        let ys: Vec<Value> = self.ctx.fields(es.y).into_iter().map(|f| f.value).collect();
        let mut i = 0;
        while i < es.edits.len() {
            let last_end = i;
            let start;
            (start, i) = self.find_run(es, i);
            self.print_skipped(start - last_end);
            for e in &es.edits[start..i] {
                let xi = e.xsel.as_ref().and_then(|s| s.index).unwrap_or(0);
                let yi = e.ysel.as_ref().and_then(|s| s.index).unwrap_or(0);
                match (e.kind, &e.sub) {
                    (DiffKind::UniqueX, _) => self.print_elem("-", xs[xi]),
                    (DiffKind::UniqueY, _) => self.print_elem("+", ys[yi]),
                    (DiffKind::Modified, Some(sub)) => self.script(sub),
                    (DiffKind::Modified, None) => {
                        self.print_elem("-", xs[xi]);
                        self.print_elem("+", ys[yi]);
                    }
                    (DiffKind::Identity, _) => self.print_elem("", xs[xi]),
                }
            }
        }
        self.print_skipped(es.edits.len() - i);
        self.indent -= 4;
        self.write("]\n");
    }

    fn print_skipped(&mut self, n: usize) {
        if n > 0 {
            self.write(&format!("... // {n} identical elements\n"));
        }
    }

    fn lookup(&mut self, v: Value, sel: Option<&Sel>) -> Option<Value> {
        let sel = sel?;
        fields(self.ctx, v, false)
            .into_iter()
            .find(|(s, _)| s.text == sel.text)
            .map(|(_, v)| v)
    }

    fn print_field_run(&mut self, es: &EditScript, start: usize, end: usize) {
        for e in &es.edits[start..end] {
            let xl = e.xsel.as_ref().map_or_else(String::new, |s| s.text.clone());
            let yl = e.ysel.as_ref().map_or_else(String::new, |s| s.text.clone());
            let xv = self.lookup(es.x, e.xsel.as_ref());
            let yv = self.lookup(es.y, e.ysel.as_ref());
            match (e.kind, &e.sub) {
                (DiffKind::UniqueX, _) => self.print_field("-", &xl, xv),
                (DiffKind::UniqueY, _) => self.print_field("+", &yl, yv),
                (DiffKind::Modified, Some(sub)) => {
                    self.write(&xl);
                    self.write(": ");
                    self.script(sub);
                }
                (DiffKind::Modified, None) => {
                    self.print_field("-", &xl, xv);
                    self.print_field("+", &yl, yv);
                }
                (DiffKind::Identity, _) => self.print_field("", &xl, xv),
            }
        }
    }

    /// Go's `fmt.Sprintf("%+v", v)`: the value as CUE, defaults taken.
    fn value_text(&mut self, v: Option<Value>) -> String {
        let Some(v) = v else {
            return "_|_".to_owned();
        };
        let mut opts = PrintOptions::default();
        "\t".clone_into(&mut opts.indent);
        let s = self.ctx.print(v, &opts);
        let s = s.trim_end_matches('\n');
        if self.ctx.kind(v) == Kind::STRUCT {
            if s.is_empty() {
                return "{}".to_owned();
            }
            let body: Vec<String> = s.lines().map(|l| format!("\t{l}")).collect();
            return format!("{{\n{}\n}}", body.join("\n"));
        }
        s.to_owned()
    }

    fn print_field(&mut self, prefix: &'static str, label: &str, v: Option<Value>) {
        self.prefix = prefix;
        let text = self.value_text(v);
        self.write(&format!("{label}: {text}\n"));
        self.prefix = "";
    }

    fn print_elem(&mut self, prefix: &'static str, v: Value) {
        self.prefix = prefix;
        let text = self.value_text(Some(v));
        self.write(&format!("{text},\n"));
        self.prefix = "";
    }
}
