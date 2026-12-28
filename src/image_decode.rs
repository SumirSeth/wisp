use windows::{
    Graphics::Imaging::BitmapDecoder,
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
    core::{GUID, Result},
};

pub(crate) fn decoder(bytes: &[u8], codec: Option<GUID>) -> Result<BitmapDecoder> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    match codec {
        Some(codec) => BitmapDecoder::CreateWithIdAsync(codec, &stream)?.join(),
        None => BitmapDecoder::CreateAsync(&stream)?.join(),
    }
}
