use cuecue_codegen::CueSchema;

#[derive(CueSchema)]
union U {
    a: u8,
    b: u16,
}

fn main() {}
