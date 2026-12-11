#!/usr/bin/env python3
"""Regenerate the benchmark corpus under tests/bench/cases.

Usage: scripts/bench-corpus.py [--fetch CUENV_SRC]

Bench cases use the conformance txtar format (`arg:`/`vendor:` header lines,
`-- in/PATH --` inputs), without an expectation: correctness is the job of
tests/conformance, and scripts/bench-oracle.sh records the oracle's exit status
and output hash next to its timings. `vendor:` paths resolve under
tests/conformance/vendor.

Without --fetch only the offline parts are rewritten:
  upstream/  cue/testdata/benchmarks/*.txtar and eval/issue4512.txtar, taken
             from the already-harvested conformance cases.
  issues/    inline repros from cue-lang/cue issues (docs/PERFORMANCE.md),
             as NAME.{small,medium,large}.txtar where the repro scales.
  cuenv/     dependsOn chains and fan-in over the vendored cuenv schema.
With --fetch (network) also:
  cuenv/repo.txtar  the root env.cue of a cuenv checkout plus its schema.
  issues/3185       the attachment of cue-lang/cue#3185.
  thirdparty/       pinned snapshots of real projects (THIRDPARTY below),
                    pruned to the packages the benchmarked instance imports.
"""

import re
import shutil
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH = ROOT / "tests/bench"
CASES = BENCH / "cases"
CONFORMANCE = ROOT / "tests/conformance/cases"
SIZES = ("small", "medium", "large")


def write_case(case_id, source, files, args=(), vendor=None, note=None):
    lines = [f"# source: {source}\n"]
    if note:
        lines += [f"# {n}\n" for n in note.splitlines()]
    lines += [f"arg: {a}\n" for a in args]
    if vendor:
        lines.append(f"vendor: {vendor}\n")
    for name, content in files:
        if content and not content.endswith("\n"):
            content += "\n"
        lines.append(f"-- in/{name} --\n{content}")
    path = CASES / f"{case_id}.txtar"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("".join(lines))


def strip_expect(text):
    return re.split(r"^-- expect/", text, maxsplit=1, flags=re.M)[0]


# --- upstream ---------------------------------------------------------------


def upstream():
    srcs = sorted((CONFORMANCE / "cue/benchmarks").glob("*.txtar"))
    srcs.append(CONFORMANCE / "cue/eval/issue4512.txtar")
    for f in srcs:
        out = CASES / "upstream" / f.name
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(strip_expect(f.read_text()))


# --- issues -----------------------------------------------------------------


def issue(n):
    return f"https://github.com/cue-lang/cue/issues/{n}"


def scaled(name, n, sizes, gen, note, lang=None):
    """Writes issues/NAME.SIZE for each (size label, parameter) pair."""
    mod = [("cue.mod/module.cue", f'module: "example.com/repro"\nlanguage: version: "{lang}"\n')] if lang else []
    for label, p in zip(SIZES, sizes):
        write_case(f"issues/{name}.{label}", issue(n), mod + [("in.cue", gen(p))], ["in.cue"],
                   note=f"{note}; parameter = {p}")


def chain(prefix, depth, body=lambda i, prev: f'{{cmd: "x", deps: [{prev}]}}'):
    rows = [f'\t{prefix}0: {{cmd: "x"}}']
    rows += [f"\t{prefix}{i}: {body(i, f'{prefix}{i - 1}')}" for i in range(1, depth + 1)]
    return "\n".join(rows)


def g4540(d):
    return f"""#Task: {{cmd: string, deps?: [...#Node]}}
#Group: {{type: "group"}}
#Node: #Task | #Group

tasks: [string]: (#Task | #Group)
tasks: {{
{chain("n", d)}
}}
"""


def g4512_fanin(d):
    rows = ['\ta0: {cmd: "x"}', '\tb0: {cmd: "x"}']
    for i in range(1, d + 1):
        for x in "ab":
            rows.append(f'\t{x}{i}: {{cmd: "x", deps: [a{i - 1}, b{i - 1}]}}')
    body = "\n".join(rows)
    return f"#T: {{cmd: string, deps?: [...#T]}}\ntasks: [string]: #T\ntasks: {{\n{body}\n}}\n"


def g4512_embedded(d):
    return f"""#T: {{
	cmd?:    string
	script?: string
	({{cmd!: string, script?: _|_}} | {{script!: string, cmd?: _|_}})
	deps?: [...#T]
}}
tasks: [string]: #T
tasks: {{
{chain("n", d)}
}}
"""


def g4512_union(d):
    return f"""#Task: {{
	type?:   _|_
	cmd?:    string
	script?: string
	({{cmd!: string, script?: _|_}} | {{script!: string, cmd?: _|_}})
	env?: [string]: string | {{secret: string}}
	deps?: [...#Node]
}}
#Group: {{
	type: "group"
	deps?: [...#Node]
	[!~"^(type|deps)$"]: #Task | #Group
}}
#Sequence: [...#Node]
#Node: #Task | #Group | #Sequence
tasks: [string]: ((#Task | #Group) & {{_kind: "task"}}) | #Sequence
tasks: {{
{chain("n", d)}
}}
"""


F4531 = """#F: {
	#type!: "string" | "number" | "bool"
	out: type: #type
} | {
	#type!: ["object", _]
	out: {
		type:       "object"
		properties: {for name, t in #type[1] {(name): (#F & {#type: t}).out}}
	}
} | {
	#type!: ["map", _]
	let value = #type[1]
	out: {
		type:                 "object"
		additionalProperties: (#F & {#type: value}).out
	}
} | {
	#type!: ["set", _]
	let value = #type[1]
	out: {
		type:  "array"
		items: (#F & {#type: value}).out
	}
} | {
	#type!: ["list", _]
	let value = #type[1]
	out: {
		type:  "array"
		items: (#F & {#type: value}).out
	}
}
"""


def g4531(p):
    count, depth = p
    t = '"string"'
    for _ in range(depth):
        t = f'["list", {t}]'
    return f"""import "list"

{F4531}
attrs: {{for i in list.Range(0, {count}, 1) {{"f\\(i)": {t}}}}}

out: {{for name, t in attrs {{(name): (#F & {{#type: t}}).out}}}}
"""


def g2850(n):
    lines = "\n".join(["\t{} | {c: string}"] * n)
    return f"#def: {{\n{lines}\n\t{{}} | {{a: string}}\n}}\nx: #def\nx: c: \"foo\"\n"


def g2854(levels):
    names = "abcdefghijklmnopqrstuvwxyz"
    rows = ['a: ["lol", "lol", "lol", "lol", "lol", "lol", "lol", "lol", "lol"]']
    for i in range(1, levels):
        p = names[i - 1]
        rows.append(f"{names[i]}: [{', '.join([p] * 9)}]")
    return "\n".join(rows) + "\n"


def g2854_hidden(levels):
    names = "abcdefghijklmnopqrstuvwxyz"
    rows = ['_a: ["lol", "lol", "lol", "lol", "lol", "lol", "lol", "lol", "lol"]']
    for i in range(1, levels):
        p = "_" + names[i - 1]
        rows.append(f"_{names[i]}: [{', '.join([p] * 9)}]")
    top = "_" + names[levels - 1]
    return "\n".join(rows) + f"\nout: {top}{'[8]' * levels}\n"


def g3881(n):
    return f"""package p

import "list"

out: #Output & {{#input: _input}}

_input: {{
	for n in list.Range(1, {n}, 1) {{
		"A\\(n)": "B\\(n)": name: "name\\(n)"
	}}
}}
#Embed: [string]: string
#Output: {{
	#Embed
	#input: _

	for _, lvlA in #input {{
		for nameB, lvlB in lvlA {{
			(nameB): lvlB.name
		}}
	}}
}}
"""


def g4475(n):
    alts = "\n".join(f'\t{{t!: "r{i}", out: next: (#T & {{t: "leaf"}}).out}} |' for i in range(1, n + 1))
    return f"""out: (#T & {{t: "r1"}}).out

#T: {{
	{{t!: "leaf", out: {{}}}} |
{alts.rstrip(" |")}
}}
"""


def g4377(groups):
    rows = []
    for g in range(groups):
        rows += [f'\ts{g}: type: "string"', f'\tb{g}: type: "bool"', f'\tl{g}: type: ["list", "string"]']
    fields = "\n".join(rows)
    return f"""out: {{
	for name, info in fields {{
		(name): (#fieldTransform & {{#type: info.type}}).out
	}}
}}

#fieldTransform: F={{
	#type!: "string" | "bool"
	out: {{}}
}} | {{
	#type!: ["list", _]
	out: items: (#fieldTransform & {{#type: F.#type[1]}}).out
}} | {{
	#type!: ["a", _]
	out: items: (#fieldTransform & {{#type: F.#type[1]}}).out
}} | {{
	#type!: ["b", _]
	out: items: (#fieldTransform & {{#type: F.#type[1]}}).out
}} | {{
	#type!: ["c", _]
	out: items: (#fieldTransform & {{#type: F.#type[1]}}).out
}} | {{
	#type!: ["d", _]
	out: items: (#fieldTransform & {{#type: F.#type[1]}}).out
}}

fields: {{
{fields}
}}
"""


# Static repros: (issue, case name, files, args, note).
STATIC = [
    (1044, "1044", [("in.cue", """A: #TypedObject & {
	childs: {
		B: #TypedObject & {}
	}
}

#TypedObject: {
	type: #Type | *"string"
	childs: [_]: #TypedObject
}

#Type: #BasicType | #ComplexType | [#BasicType] | [#ComplexType]
#ComplexType: [_]: #Type

#BasicType: "int" | "uint" | "string"
""")], ["in.cue"], "recursive definition with list disjuncts and a default"),
    (1044, "1044-embed", [("in.cue", """#m1: {
	#f1: [...]
	f2: #f1
}

#m2: {
	#m1
	#f1: *[] | [...]
}

#s1: #m1
#s2: #m1
#s3: #m2
#s4: #m2
#s5: #m2

x: {
	#s1
	#s2
	#s3
	#s4
	#s5
}
""")], ["in.cue"], "second repro from the comments"),
    (4603, "4603", [("in.cue", """#M: {b: _, c: {for k, v in b {h: v}}}
n: len((#M & {b: {y: 2}}).c) == 1
""")], ["in.cue"], "Go v0.18.0 hangs here (v0.16.1 prints n: true)"),
    (4603, "4603-helm", [("in.cue", """Helm: {
	values: {...} | *{}
}

t: (Helm & {}).values.missing != _|_
""")], ["in.cue"], "Go v0.18.0 hangs here"),
    (4603, "4603-list", [("in.cue", """a: {r?: int} | int
a: {}
r: [if true {a}][0].r != _|_
""")], ["-e", "r", "in.cue"], "Go v0.18.0 hangs here"),
    (4527, "4527", [("in.cue", """package p

X: {
	input: a: _
	output: input.a
}
root: {
	a:  _a.output
	_a: X & {input: root}
}
""")], ["in.cue"], "structural cycle; Go hangs only with CUE_DEBUG=sharing=0"),
    (4421, "4421", [("in.cue", """@experiment(try)
@experiment(aliasv2)

_Foo: {
	let _self = self
	optBool?: bool
	container?: args: _
	try {
		container: args: ["\\(_self.optBool?)"]
	}
}

out: (_Foo & {}).missing
""")], ["in.cue"], "reduced repro from the comments; hangs on Go master"),
    (4422, "4422", [("in.cue", """@experiment(aliasv2)

import (
	"net"
	"list"
)

definitions: {}
#Environment: {
	let this = self
	settings: servicemap: {
		let _domain = {}
		x: *"\\(_domain)" | net.FQDN
	}
	components: [string]: [string]: {
		#EnvSettings:     _
		update_strategy!: string
		if update_strategy == "single" {host_count: 1}
	}
	for c, cv in self.components
	for s, sv in cv {
		components: (c): (s): cluster_hosts: [
			for id in list.Range(1, sv.host_count + 1, 1) {
				"\\(self.settings.hostname_prefix)\\(id)"
			},
		]
	}
	for c, cv in self.components
	for s, sv in cv
	for host in sv.cluster_hosts {
		hosts: (host): servicemap: *settings.servicemap | definitions.#Servicemap
	}
	for host, _ in this.hosts {}

	components: {
		clients: admin:       {update_strategy: "rolling", host_count: 2}
		artefactstore: store: {update_strategy: "single"}
	}
	components: [_]: [_]~(_,data): {
		#EnvSettings: settings
		data
	}
}
""")], ["in.cue"], "comprehension hang in v0.17"),
    (4422, "4422-reduced", [("in.cue", """@experiment(aliasv2)

out: {
	settings: domain: {
		let _zero = 0
		x: _zero
	}
	components: {
		[_]: clusters: [for _ in [1, 2] { self.settings.missing }]
		comp1: {}
		comp2: {}
	}

	for _, cv in components
	for host in cv.clusters {
		hosts: (host): *settings.domain | 123
	}

	for host, _ in self.hosts {}
}
""")], ["in.cue"], "reduced repro from the comments; an error is the right answer"),
    (4526, "4526", [("cue.mod/module.cue", 'module: "example.com/repro"\nlanguage: version: "v0.17.1"\n'), ("x.cue", """package repro

early: out.a.items

#Flags: flags: enabled: bool | *false

input: a: #Flags

#Inner: {
	cfg: _
	items: {
		if cfg.flags.enabled {x: 1}
	}
}

#Outer: O={
	cfg:   #Flags
	inner: #Inner & {cfg: O.cfg}
	items: {for k, v in O.inner.items {(k): v}}
}

out: a: #Outer & {cfg: input.a}
""")], [], "default lost after an early read"),
    (4528, "4528", [("x.cue", """@experiment(explicitopen)

package p

#B: {x: 2}
#C: {x: 2}

#D: c: (#B & #C)...
d: #D
m: d.c & {y: 3}
""")], ["x.cue"], "explicitopen through a regular field"),
    (4529, "4529", [("x.cue", """@experiment(explicitopen)

package p

#B: {x: 2}
w: #B

c1: #B...
c1: #B
m1: c1 & {y: 3}

c2: #B
c2: #B...
m2: c2 & {y: 3}

c3: w...
c3: w
m3: c3 & {y: 3}

c4: w
c4: w...
m4: c4 & {y: 3}
""")], ["x.cue"], "explicitopen and declaration order"),
    (4530, "4530", [("x.cue", """package p

#A: {x: 1}
#B: {x: 2}
D: *#A | #B

#E: c: D
e: #E
e: c: b
b: #B
""")], ["x.cue"], "default and a forward reference that excludes it"),
    (4532, "4532", [("cue.mod/module.cue", 'module: "example.com/repro"\nlanguage: version: "v0.16.1"\n'), ("x.cue", """package repro

#Lookup: {
	key: string

	let _resolved = {role: string | *"a"} & {role: "b"}

	names: {for k, v in _resolved if v != "" {(k): v}}
}

#Select: {
	#config: {
		key: string
		wanted: [string]: {}
	}

	let _lookup = #Lookup & {key: #config.key}

	let _picked = {
		for k, _ in #config.wanted if _lookup.names[k] != _|_ {
			(_lookup.names[k]): true
		}
	}

	out: [for k, _ in _picked {k}]
}

x: (#Select & {#config: {
	key: "k"
	wanted: other: {}
}}).out
""")], [], "let built by an empty comprehension"),
    (4595, "4595", [("cue.mod/module.cue", 'module: "example.com/repro"\nlanguage: version: "v0.16.0"\n'), ("p.cue", """out: #R.data
c: t: k: "v"
#R: {
	values: {if true {T: c.t}}
	data: [for k, v in values {v.k}]
}
""")], ["-e", "out", "p.cue"], "field added by a comprehension, first read by a for loop"),
]


def issues():
    scaled("4540-inline-union", 4540, (6, 10, 14), g4540, "inline-union chain, depth in edges")
    scaled("4512-fanin", 4512, (8, 12, 16), g4512_fanin, "typed fan-in, depth")
    scaled("4512-embedded", 4512, (8, 14, 20), g4512_embedded, "chain with embedded disjunction, depth")
    scaled("4512-union", 4512, (4, 6, 8), g4512_union, "reduced cuenv union, depth")
    scaled("4531", 4531, ((200, 1), (2000, 3), (2000, 6)), g4531, "discriminated recursive disjunction, (attrs, depth)")
    scaled("2850", 2850, (5, 10, 20), g2850, "closedness x disjunction, disjunct lines")
    scaled("2854-laughs", 2854, (3, 4, 5), g2854, "billion laughs exported in full, levels")
    scaled("2854-laughs-hidden", 2854, (5, 7, 9), g2854_hidden, "billion laughs hidden, one leaf exported, levels")
    scaled("3881", 3881, (100, 300, 1000), g3881, "comprehension into closed embed, list.Range end")
    scaled("4475", 4475, (4, 6, 8), g4475, "struct-wrapped recursive disjunction, disjuncts")
    scaled("4377", 4377, (4, 16, 64), g4377, "recursive disjunction per field, field groups",
           lang="v0.16.0")  # F= alias predates v0.18
    for n, name, files, args, note in STATIC:
        write_case(f"issues/{name}", issue(n), files, args, note=note)


def fetch_3654():
    """#3654: the program in the issue body (fetched with gh)."""
    out = subprocess.run(["gh", "issue", "view", "-R", "cue-lang/cue", "3654", "--json", "body", "--jq", ".body"],
                         check=True, capture_output=True, text=True).stdout
    m = re.search(r"```\n(import \"strings\".*?)```", out, re.S)
    if not m:
        sys.exit("bench-corpus: no program in cue-lang/cue#3654")
    # The program predates v0.18's postfix aliases.
    mod = ("cue.mod/module.cue", 'module: "example.com/repro"\nlanguage: version: "v0.11.0"\n')
    write_case("issues/3654", issue(3654), [mod, ("in.cue", m.group(1))], ["in.cue"],
               note="200-line program from the issue body")


def fetch_3185():
    url = "https://github.com/user-attachments/files/15509326/grpc_reproducer.txt"
    text = urllib.request.urlopen(url, timeout=60).read().decode()
    files, name, buf = [], None, []
    for line in text.splitlines(keepends=True):
        m = re.fullmatch(r"-- (.+?) --\n?", line)
        if m:
            if name:
                files.append((name, "".join(buf)))
            name, buf = m.group(1), []
        elif name:
            buf.append(line)
    if name:
        files.append((name, "".join(buf)))
    write_case("issues/3185", issue(3185), files, [], note=f"attachment {url}")


# --- cuenv ------------------------------------------------------------------

CUENV_VENDOR = "github.com/cuenv/cuenv"
CUENV_MOD = ("cue.mod/module.cue", 'module: "example.com/consumer"\nlanguage: version: "v0.18.0"\n')
CUENV_BASE = ("project.cue", 'package cuenv\n\nimport "github.com/cuenv/cuenv/schema"\n\nschema.#Base...\n')


def cuenv_project(name, imports, tasks):
    imp = "\n".join(f'\t{a} "example.com/consumer/{p}:cuenv"' for a, p in imports)
    return f"""package cuenv

import (
	"github.com/cuenv/cuenv/schema"
{imp}
)

schema.#Project

name: "{name}"

let _tasks = tasks

tasks: {{
{tasks}
}}
"""


def cuenv():
    for label, n in zip(SIZES, (10, 50, 200)):
        # One package per link: p{i} depends on p{i-1}'s build through its import.
        files = [CUENV_MOD, CUENV_BASE]
        for i in range(n):
            imports = [(f"prev", f"p{i - 1}")] if i else []
            deps = "dependsOn: [prev.tasks.build], " if i else ""
            body = f'\tbuild: {{command: "true", {deps}inputs: ["src/**"], outputs: ["out/{i}"]}}'
            files.append((f"p{i}/project.cue", cuenv_project(f"p{i}", imports, body)))
        write_case(f"cuenv/chain-packages.{label}", "generated", files, [f"./p{n - 1}"], CUENV_VENDOR,
                   note=f"dependsOn chain across {n} packages")
        # One project, a chain of n tasks.
        body = "\n".join(
            f'\tt{i}: {{command: "true"' + (f", dependsOn: [_tasks.t{i - 1}]" if i else "") + "}"
            for i in range(n))
        files = [CUENV_MOD, CUENV_BASE, ("app/project.cue", cuenv_project("app", [], body))]
        write_case(f"cuenv/chain-tasks.{label}", "generated", files, ["./app"], CUENV_VENDOR,
                   note=f"dependsOn chain of {n} tasks in one project")
    for label, d in zip(SIZES, (4, 8, 12)):
        rows = ['\ta0: {command: "true"}', '\tb0: {command: "true"}']
        for i in range(1, d + 1):
            for x in "ab":
                rows.append(f'\t{x}{i}: {{command: "true", dependsOn: [_tasks.a{i - 1}, _tasks.b{i - 1}]}}')
        files = [CUENV_MOD, CUENV_BASE, ("app/project.cue", cuenv_project("app", [], "\n".join(rows)))]
        write_case(f"cuenv/fanin.{label}", "generated", files, ["./app"], CUENV_VENDOR,
                   note=f"dependsOn fan-in, two tasks per level, depth {d}")


def cuenv_repo(src):
    """The cuenv repository's own root config: env.cue, schema, contrib and embedded files."""
    git = ["git", "-C", str(src)]
    rev = subprocess.run(git + ["rev-parse", "HEAD"], check=True, capture_output=True, text=True).stdout.strip()
    tracked = subprocess.run(git + ["ls-files", "env.cue", "cue.mod/module.cue", "schema/*.cue", "contrib/*.cue"],
                             check=True, capture_output=True, text=True).stdout.split()
    env = (src / "env.cue").read_text()
    embeds = EMBED.findall(env)
    files = [(p, (src / p).read_text()) for p in sorted(set(tracked + embeds))]
    # cuenv writes scripts.gen.cue for scriptDirs at load time; mirror that.
    gen = ["package cuenv", ""]
    for s in sorted((src / "scripts/ci").iterdir()):
        gen.append(f'scripts: "ci-{s.stem}": file: "scripts/ci/{s.name}"')
    files.append(("scripts.gen.cue", "\n".join(gen) + "\n"))
    write_case("cuenv/repo", f"https://github.com/cuenv/cuenv/tree/{rev}", files, [],
               note="license: AGPL-3.0, see tests/bench/licenses/cuenv.LICENSE\n"
                    "scripts.gen.cue is what cuenv generates for scriptDirs")
    shutil.copyfile(src / "license.md", BENCH / "licenses/cuenv.LICENSE")


# --- third-party ------------------------------------------------------------

# name: (repo, commit, subdir, license file, [(case, instance dirs, args)]).
THIRDPARTY = {
    "vector": ("vectordotdev/vector", "90756772d97982f9f72ade67f8fbef8557fe6862", "website/cue", "LICENSE",
               [("components", None, ["-e", "components"])]),
    "timoni-redis": ("stefanprodan/timoni", "332facc60f12c388a3e432d4f4a146339b0b2193", "examples/redis", "LICENSE",
                     [("apply", ["."], ["-t", "debug", "-t", "name=redis", "-t", "namespace=test", "-t", "mv=1.0.0",
                                        "-t", "kv=1.28.0", "-e", "timoni.apply", "."])]),
    "bank-of-holos": ("holos-run/bank-of-holos", "cc8facae3a8ce3c4b6ca480076ce92418a03cf91", "", "LICENSE",
                      [("platform", ["platform"], ["-e", "holos", "./platform"]),
                       ("argocd", ["projects/argocd/components/argocd"],
                        ["-t", "holos_component_name=argocd", "-t",
                         "holos_component_path=projects/argocd/components/argocd", "-t", "project=argocd",
                         "-t", "cluster=management", "-t", 'holos_component_labels={"app":"argocd"}',
                         "-e", "holos", "./projects/argocd/components/argocd"])]),
}

IMPORT_BLOCK = re.compile(r"^import\s*\((.*?)^\)", re.M | re.S)
IMPORT_LINE = re.compile(r'^import\s+(?:\w+\s+)?"([^"]+)"', re.M)
IMPORT_SPEC = re.compile(r'"([^"]+)"')
EMBED = re.compile(r'@embed\(file="?([^,")]+)')  # glob= embeds are not followed


def imports_of(text):
    out = IMPORT_LINE.findall(text)
    for block in IMPORT_BLOCK.findall(text):
        out += IMPORT_SPEC.findall(block)
    return [p.split(":")[0] for p in out]


def prune(mod, dirs):
    """Files of the instances in `dirs` (module-relative) and every package they
    import, transitively, plus the .cue files of ancestor directories (CUE merges
    same-named packages down the directory tree)."""
    module = re.search(r'module:\s*"([^"@]+)', (mod / "cue.mod/module.cue").read_text()).group(1)
    keep, todo, seen = {"cue.mod/module.cue"}, list(dirs), set()
    while todo:
        d = Path(todo.pop())
        if d in seen:
            continue
        seen.add(d)
        stop = Path("cue.mod") / d.relative_to("cue.mod").parts[0] if d.parts[:1] == ("cue.mod",) else Path(".")
        anc = d
        while True:
            for f in sorted((mod / anc).glob("*.cue")):
                rel = f.relative_to(mod)
                if str(rel) in keep:
                    continue
                keep.add(str(rel))
                text = f.read_text()
                keep.update(str((rel.parent / e)) for e in EMBED.findall(text))
                for imp in imports_of(text):
                    if "." not in imp.split("/")[0]:
                        continue  # standard library
                    if imp == module or imp.startswith(module + "/"):
                        todo.append(imp[len(module):].lstrip("/") or ".")
                    for kind in ("gen", "pkg", "usr"):
                        if (mod / "cue.mod" / kind / imp).is_dir():
                            todo.append(f"cue.mod/{kind}/{imp}")
            if anc == stop or anc == Path("."):
                break
            anc = anc.parent
    return sorted(keep)


def thirdparty():
    lic_dir = BENCH / "licenses"
    with tempfile.TemporaryDirectory() as tmp:
        for name, (repo, rev, sub, lic, cases) in THIRDPARTY.items():
            clone = Path(tmp) / name
            run = lambda *a: subprocess.run(["git", "-C", str(clone), *a], check=True, capture_output=True)
            clone.mkdir()
            run("init", "-q")
            run("remote", "add", "origin", f"https://github.com/{repo}")
            run("fetch", "-q", "--depth", "1", "origin", rev)
            run("checkout", "-q", "FETCH_HEAD")
            mod = clone / sub
            shutil.copyfile(clone / lic, lic_dir / f"{name}.LICENSE")
            for case, dirs, args in cases:
                if dirs is None:
                    # A package-less file set: every .cue file, as the project's own scripts pass them.
                    paths = sorted(str(p.relative_to(mod)) for p in mod.rglob("*.cue"))
                    paths = [p for p in paths if not p.startswith("reference/releases/")]
                    args = args + paths
                else:
                    paths = prune(mod, dirs)
                files = [(p, (mod / p).read_text()) for p in paths]
                write_case(f"thirdparty/{name}/{case}", f"https://github.com/{repo}/tree/{rev}/{sub}", files, args,
                           note=f"license: see tests/bench/licenses/{name}.LICENSE")


def main():
    fetch = None
    if sys.argv[1:2] == ["--cuenv"] and len(sys.argv) == 3:
        # cuenv is AGPL-3.0: these cases are fetched, never committed
        # (scripts/fetch-cuenv-fixtures.sh).
        shutil.rmtree(CASES / "cuenv", ignore_errors=True)
        (BENCH / "licenses").mkdir(parents=True, exist_ok=True)
        cuenv()
        cuenv_repo(Path(sys.argv[2]))
        return
    if sys.argv[1:2] == ["--fetch"] and len(sys.argv) == 3:
        fetch = Path(sys.argv[2])
    elif len(sys.argv) != 1:
        sys.exit(__doc__)
    # Drop stale cases; fetched ones survive an offline run.
    fetched = {"issues/3185", "issues/3654", "cuenv/repo"}
    for sub in ("upstream", "issues"):
        for p in (CASES / sub).rglob("*.txtar"):
            if fetch or str(p.relative_to(CASES).with_suffix("")) not in fetched:
                p.unlink()
    upstream()
    issues()
    if fetch:
        (BENCH / "licenses").mkdir(parents=True, exist_ok=True)
        shutil.rmtree(CASES / "thirdparty", ignore_errors=True)
        fetch_3654()
        fetch_3185()
        thirdparty()


if __name__ == "__main__":
    main()
