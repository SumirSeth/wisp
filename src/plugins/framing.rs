use std::io::{self, Read, Write};

pub(super) fn read_message(
    mut input: impl Read,
    mut accept_frame: impl FnMut() -> io::Result<()>,
) -> io::Result<wisp_plugin_api::Message> {
    use wisp_plugin_api::{HEADER, MAX_FRAME, decode, payload_len};
    let mut frame = [0; HEADER + MAX_FRAME];
    loop {
        let (header, payload) = frame.split_first_chunk_mut::<HEADER>().unwrap();
        input.read_exact(header)?;
        let len = payload_len(*header).map_err(io::Error::other)?;
        accept_frame()?;
        input.read_exact(&mut payload[..len])?;
        match decode(&frame[..HEADER + len]) {
            Err(wisp_plugin_api::Error::UnknownRoute(_)) => continue,
            result => return result.map_err(io::Error::other),
        }
    }
}

pub(super) fn write_message(message: &wisp_plugin_api::Message, mut output: impl Write) -> io::Result<()> {
    let mut frame = [0; wisp_plugin_api::HEADER + wisp_plugin_api::MAX_FRAME];
    let len = wisp_plugin_api::encode(message, &mut frame).map_err(io::Error::other)?;
    output.write_all(&frame[..len])
}

#[cfg(test)]
mod tests {
    use super::*;
    use wisp_plugin_api::{Error, Message, Number, Route};

    #[test]
    fn skips_only_well_framed_unknown_routes() {
        let unknown = [3, 0, 0, 0, 1, 255, 42];
        let message = Message::V01(Route::Initialized { id: Number::MIN });
        let mut stream = unknown.to_vec();
        write_message(&message, &mut stream).unwrap();
        let mut frames = 0;
        let decoded = read_message(stream.as_slice(), || {
            frames += 1;
            Ok(())
        });
        assert_eq!(decoded.unwrap(), message);
        assert_eq!(frames, 2);
        assert_eq!(
            read_message(stream.as_slice(), || Err(io::ErrorKind::InvalidData.into()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            read_message(&unknown[..6], || Ok(())).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );

        stream[4] = 2;
        let error = read_message(stream.as_slice(), || Ok(())).unwrap_err();
        assert_eq!(error.get_ref().unwrap().downcast_ref::<Error>(), Some(&Error::Version));

        // A known route with an invalid boolean stays fatal.
        let malformed = [11, 0, 0, 0, 1, 24, 1, 0, 0, 0, 0, 0, 0, 0, 2];
        let error = read_message(malformed.as_slice(), || Ok(())).unwrap_err();
        assert_eq!(error.get_ref().unwrap().downcast_ref::<Error>(), Some(&Error::Tag));
    }
}
