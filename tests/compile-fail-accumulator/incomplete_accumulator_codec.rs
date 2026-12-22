use salsa::plumbing::accumulator::{AccumulatorCodec, AccumulatorCodecImpl};

#[salsa::accumulator]
struct Diagnostic;

struct IncompleteCodec;

impl AccumulatorCodecImpl<Diagnostic> for IncompleteCodec {
    fn serialize<S: serde::Serializer>(_: &Diagnostic, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_unit()
    }
}

fn main() {
    let _ = AccumulatorCodec::<Diagnostic>::new::<IncompleteCodec>();
}
