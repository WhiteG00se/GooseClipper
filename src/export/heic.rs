//! Turns a single-frame H.265 MP4 into a HEIC picture, which FFmpeg can't write itself.

/// The contents of the first box named `name`.
fn find_box<'a>(mut data: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    while data.len() >= 8 {
        let mut header = 8;
        let mut size = u32::from_be_bytes(data[..4].try_into().ok()?) as usize;
        if size == 1 {
            size = u64::from_be_bytes(data.get(8..16)?.try_into().ok()?) as usize;
            header = 16;
        } else if size == 0 {
            size = data.len();
        }
        let content = data.get(header..size)?;
        if &data[4..8] == name {
            return Some(content);
        }
        data = &data[size..];
    }
    None
}

fn make_box(name: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let content = parts.concat();
    let mut out = ((content.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(name);
    out.extend(content);
    out
}

pub fn from_mp4(mp4: &[u8], (width, height): (u32, u32)) -> Result<Vec<u8>, String> {
    let entry = [b"trak", b"mdia", b"minf", b"stbl", b"stsd"]
        .into_iter()
        .fold(find_box(mp4, b"moov"), |data, name| find_box(data?, name))
        .and_then(|stsd| find_box(stsd.get(8..)?, b"hvc1"));
    let config = entry.and_then(|e| find_box(e.get(78..)?, b"hvcC"));
    let (Some(config), Some(picture)) = (config, find_box(mp4, b"mdat")) else {
        return Err("Failed to create the HEIC picture".to_string());
    };

    const VERSION_0: [u8; 4] = [0; 4];
    let ftyp = make_box(b"ftyp", &[b"heic", &[0; 4], b"mif1", b"heic"]);
    let hdlr = make_box(b"hdlr", &[&VERSION_0, &[0; 4], b"pict", &[0; 13]]);
    let pitm = make_box(b"pitm", &[&VERSION_0, &[0, 1]]);
    let infe = make_box(b"infe", &[&[2, 0, 0, 0], &[0, 1, 0, 0], b"hvc1", &[0]]);
    let iinf = make_box(b"iinf", &[&VERSION_0, &[0, 1], &infe]);

    let ispe = make_box(b"ispe", &[&VERSION_0, &width.to_be_bytes(), &height.to_be_bytes()]);
    // BT.709 colors, limited range
    let colr = make_box(b"colr", &[b"nclx", &[0, 1, 0, 1, 0, 1, 0]]);
    let pixi = make_box(b"pixi", &[&VERSION_0, &[3, 8, 8, 8]]);
    let ipco = make_box(b"ipco", &[&make_box(b"hvcC", &[config]), &ispe, &colr, &pixi]);
    // One item with four properties. The decoder must understand the first one.
    let ipma = make_box(b"ipma", &[&VERSION_0, &[0, 0, 0, 1, 0, 1, 4, 0x81, 2, 3, 4]]);
    let iprp = make_box(b"iprp", &[&ipco, &ipma]);

    let meta = |offset: u32| {
        // 4-byte offsets and lengths, one item with one extent
        let iloc = make_box(
            b"iloc",
            &[
                &VERSION_0,
                &[0x44, 0, 0, 1, 0, 1, 0, 0, 0, 1],
                &offset.to_be_bytes(),
                &(picture.len() as u32).to_be_bytes(),
            ],
        );
        make_box(b"meta", &[&VERSION_0, &hdlr, &pitm, &iloc, &iinf, &iprp])
    };
    let offset = ftyp.len() + meta(0).len() + 8;
    Ok([ftyp, meta(offset as u32), make_box(b"mdat", &[picture])].concat())
}
