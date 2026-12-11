//! `tool/*`: the task schemas of `cue cmd`.
//!
//! These packages only declare CUE: running a task (`exec.Run`, `file.Read`, `http.Do`, ...) is
//! host I/O, so the evaluator gives them no behaviour. Hosts that run commands implement the
//! tasks by their `$id` (e.g. `"tool/exec.Run"`).

use cuecue_eval::builtin::Package;

/// `tool/cli`.
pub fn cli() -> Package {
    Package::new("tool/cli").cue_source(
        r#"
Print: {
	$id:  _id
	_id:  "tool/cli.Print"
	text: string
}
Ask: {
	$id:      _id
	_id:      "tool/cli.Ask"
	prompt:   string
	response: string | bool
}"#,
    )
}

/// `tool/exec`.
pub fn exec() -> Package {
    Package::new("tool/exec").cue_source(
        r#"
Run: {
	$id:         _id
	_id:         "tool/exec.Run"
	cmd:         string | [string, ...string]
	dir?:        string
	env:         *{[string]: string} | [...=~"="]
	stdout:      *null | string | bytes
	stderr:      *null | string | bytes
	stdin:       *null | string | bytes
	success:     bool
	mustSucceed: bool | *true
}"#,
    )
}

/// `tool/file`.
pub fn file() -> Package {
    Package::new("tool/file").cue_source(
        r#"
Read: {
	$id:      _id
	_id:      "tool/file.Read"
	filename: !=""
	contents: *bytes | string
}
Append: {
	$id:         _id
	_id:         "tool/file.Append"
	filename:    !=""
	permissions: int | *0o666
	contents:    bytes | string
}
Create: {
	$id:         _id
	_id:         "tool/file.Create"
	filename:    !=""
	permissions: int | *0o666
	contents:    bytes | string
}
Symlink: {
	$id:      _id
	_id:      "tool/file.Symlink"
	filename: !=""
	target:   !=""
}
Glob: {
	$id:   _id
	_id:   "tool/file.Glob"
	glob:  !=""
	files: [...string]
}
Mkdir: {
	$id:           _id
	_id:           "tool/file.Mkdir"
	path:          string
	createParents: bool | *false
	permissions:   int | *0o777
}
MkdirAll: Mkdir & {
	createParents: true
}
MkdirTemp: {
	$id:     _id
	_id:     "tool/file.MkdirTemp"
	dir:     string | *""
	pattern: string | *""
	path:    string
}
RemoveAll: {
	$id:     _id
	_id:     "tool/file.RemoveAll"
	path:    string
	success: bool
}"#,
    )
}

/// `tool/http`.
pub fn http() -> Package {
    Package::new("tool/http").cue_source(
        r#"
Get:    Do & {method: "GET"}
Post:   Do & {method: "POST"}
Put:    Do & {method: "PUT"}
Delete: Do & {method: "DELETE"}
Do: {
	$id:             _id
	_id:             "tool/http.Do"
	method:          string
	url:             string
	followRedirects: *true | bool
	timeout?:        string
	tls: {
		verify:  *true | bool
		caCert?: bytes | string
	}
	request: {
		body?: bytes | string
		header: [string]:  string | [...string]
		trailer: [string]: string | [...string]
	}
	response: {
		status:     string
		statusCode: int
		body:       *bytes | string
		header: [string]:  string | [...string]
		trailer: [string]: string | [...string]
	}
}
Serve: {
	$id:         _id
	_id:         "tool/http.Serve"
	listenAddr!: string
	routing: {
		path:    *"/" | =~"^/"
		method?: string
	}
	request: {
		method: string
		url:    string
		body:   *bytes | string
		value?: _
		pathValues: [string]: string
		form: [string]:       [string, ...string]
		header: [string]:     [string, ...string]
		trailer: [string]:    [string, ...string]
	}
	response: {
		statusCode?: int & >=100 & <=999
		body?:       *bytes | string
		header?: [string]:  string | [string, ...string]
		trailer?: [string]: string | [string, ...string]
	}
}"#,
    )
}

/// `tool/os`.
pub fn os() -> Package {
    Package::new("tool/os").cue_source(
        r#"
Value: bool | number | *string | null
Name:  !="" & !~"^[$]"
Setenv: {
	$id: _id
	_id: "tool/os.Setenv"
	{[Name]: Value}
}
Getenv: {
	$id: _id
	_id: "tool/os.Getenv"
	{[Name]: Value}
}
Environ: {
	$id: _id
	_id: "tool/os.Environ"
	{[Name]: Value}
}
Clearenv: {
	$id: _id
	_id: "tool/os.Clearenv"
}"#,
    )
}
