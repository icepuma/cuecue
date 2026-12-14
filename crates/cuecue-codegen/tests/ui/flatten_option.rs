use cuecue_codegen::CueSchema;

#[derive(CueSchema)]
struct Inner {
    a: u8,
}

#[derive(CueSchema)]
struct S {
    #[serde(flatten)]
    inner: Option<Inner>,
}

fn main() {}
