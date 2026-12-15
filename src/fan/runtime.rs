// Embedded for the single-file Windows release. Existing cache files must match exactly.
const FILES: &[(&str, &[u8])] = &[
    (
        "BlackSharp.Core.dll",
        include_bytes!("../../assets/fan-engine/BlackSharp.Core.dll"),
    ),
    (
        "Bridge.exe",
        include_bytes!("../../assets/fan-engine/Bridge.exe"),
    ),
    (
        "Bridge.exe.config",
        include_bytes!("../../assets/fan-engine/Bridge.exe.config"),
    ),
    (
        "DiskInfoToolkit.dll",
        include_bytes!("../../assets/fan-engine/DiskInfoToolkit.dll"),
    ),
    (
        "HidSharp.dll",
        include_bytes!("../../assets/fan-engine/HidSharp.dll"),
    ),
    (
        "LICENSE.txt",
        include_bytes!("../../assets/fan-engine/LICENSE.txt"),
    ),
    (
        "LibreHardwareMonitorLib.dll",
        include_bytes!("../../assets/fan-engine/LibreHardwareMonitorLib.dll"),
    ),
    (
        "LpcACPIEC.bin",
        include_bytes!("../../assets/fan-engine/LpcACPIEC.bin"),
    ),
    (
        "Microsoft.Bcl.AsyncInterfaces.dll",
        include_bytes!("../../assets/fan-engine/Microsoft.Bcl.AsyncInterfaces.dll"),
    ),
    (
        "Microsoft.Bcl.HashCode.dll",
        include_bytes!("../../assets/fan-engine/Microsoft.Bcl.HashCode.dll"),
    ),
    (
        "RAMSPDToolkit-NDD.dll",
        include_bytes!("../../assets/fan-engine/RAMSPDToolkit-NDD.dll"),
    ),
    (
        "System.Buffers.dll",
        include_bytes!("../../assets/fan-engine/System.Buffers.dll"),
    ),
    (
        "System.CodeDom.dll",
        include_bytes!("../../assets/fan-engine/System.CodeDom.dll"),
    ),
    (
        "System.Collections.Immutable.dll",
        include_bytes!("../../assets/fan-engine/System.Collections.Immutable.dll"),
    ),
    (
        "System.Formats.Nrbf.dll",
        include_bytes!("../../assets/fan-engine/System.Formats.Nrbf.dll"),
    ),
    (
        "System.IO.Pipelines.dll",
        include_bytes!("../../assets/fan-engine/System.IO.Pipelines.dll"),
    ),
    (
        "System.Memory.dll",
        include_bytes!("../../assets/fan-engine/System.Memory.dll"),
    ),
    (
        "System.Numerics.Vectors.dll",
        include_bytes!("../../assets/fan-engine/System.Numerics.Vectors.dll"),
    ),
    (
        "System.Reflection.Metadata.dll",
        include_bytes!("../../assets/fan-engine/System.Reflection.Metadata.dll"),
    ),
    (
        "System.Resources.Extensions.dll",
        include_bytes!("../../assets/fan-engine/System.Resources.Extensions.dll"),
    ),
    (
        "System.Runtime.CompilerServices.Unsafe.dll",
        include_bytes!("../../assets/fan-engine/System.Runtime.CompilerServices.Unsafe.dll"),
    ),
    (
        "System.Security.AccessControl.dll",
        include_bytes!("../../assets/fan-engine/System.Security.AccessControl.dll"),
    ),
    (
        "System.Security.Principal.Windows.dll",
        include_bytes!("../../assets/fan-engine/System.Security.Principal.Windows.dll"),
    ),
    (
        "System.Text.Encodings.Web.dll",
        include_bytes!("../../assets/fan-engine/System.Text.Encodings.Web.dll"),
    ),
    (
        "System.Text.Json.dll",
        include_bytes!("../../assets/fan-engine/System.Text.Json.dll"),
    ),
    (
        "System.Threading.AccessControl.dll",
        include_bytes!("../../assets/fan-engine/System.Threading.AccessControl.dll"),
    ),
    (
        "System.Threading.Tasks.Extensions.dll",
        include_bytes!("../../assets/fan-engine/System.Threading.Tasks.Extensions.dll"),
    ),
];
pub(super) fn prepare() -> std::io::Result<std::path::PathBuf> {
    use std::fs;
    use std::io::{Error, ErrorKind, Write};
    let folder = std::path::PathBuf::from(
        std::env::var_os("ProgramW6432")
            .or_else(|| std::env::var_os("ProgramFiles"))
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "Program Files"))?,
    )
    .join("TRUONGPHATDPI")
    .join("FanDeck")
    .join("2d0691698f13f905");
    fs::create_dir_all(&folder)?;
    for &(name, data) in FILES {
        let file = folder.join(name);
        if !file.try_exists()? {
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&file)?;
            f.write_all(data)?;
        }
        if fs::read(&file)? != data {
            return Err(Error::new(
                ErrorKind::InvalidData,
                format!("Sai nội dung {}", file.display()),
            ));
        }
    }
    Ok(folder)
}
