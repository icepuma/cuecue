use cuecue_codegen::CueSchema;

#[derive(CueSchema)]
struct S {
    #[cue(min = "one")]
    a: u8,
}

fn main() {}
