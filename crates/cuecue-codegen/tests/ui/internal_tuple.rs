use cuecue_codegen::CueSchema;

#[derive(CueSchema)]
#[serde(tag = "type")]
enum E {
    A(u8, u8),
}

fn main() {}
