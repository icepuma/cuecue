use cuecue_codegen::CueSchema;

#[derive(CueSchema)]
struct S {
    #[cue(maximum = 3)]
    a: u8,
}

fn main() {}
