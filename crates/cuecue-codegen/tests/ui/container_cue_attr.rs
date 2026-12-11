use cuecue_codegen::CueSchema;

#[derive(CueSchema)]
#[cue(regex = "x")]
struct S {
    a: String,
}

fn main() {}
