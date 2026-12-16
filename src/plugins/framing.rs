use std::io::{self, Read, Write};

pub(super) fn read_message(mut input: impl Read) -> io::Result<wisp_plugin_api::Message> {
    use wisp_plugin_api::{HEADER, MAX_FRAME, decode, payload_len};
    let mut frame = [0; HEADER + MAX_FRAME];
    let (header, payload) = frame.split_first_chunk_mut::<HEADER>().unwrap();
    input.read_exact(header)?;
    let len = payload_len(*header).map_err(io::Error::other)?;
    input.read_exact(&mut payload[..len])?;
    decode(&frame[..HEADER + len]).map_err(io::Error::other)
}

pub(super) fn write_message(message: &wisp_plugin_api::Message, mut output: impl Write) -> io::Result<()> {
    let mut frame = [0; wisp_plugin_api::HEADER + wisp_plugin_api::MAX_FRAME];
    let len = wisp_plugin_api::encode(message, &mut frame).map_err(io::Error::other)?;
    output.write_all(&frame[..len])
}
