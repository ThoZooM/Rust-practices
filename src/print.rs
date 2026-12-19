use std::{io, mem, ptr};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{ERROR_CANCELLED, GetLastError, GlobalFree, SIZE},
    Graphics::Gdi::{
        CreateFontW, DEFAULT_CHARSET, DeleteDC, DeleteObject, GetDeviceCaps, GetTextExtentExPointW,
        GetTextMetricsW, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY, SelectObject, SetBkMode,
        SetTextColor, TEXTMETRICW, TRANSPARENT, TextOutW, VERTRES,
    },
    Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage},
    UI::Controls::Dialogs::{
        CommDlgExtendedError, PD_HIDEPRINTTOFILE, PD_NOPAGENUMS, PD_NOSELECTION, PD_RETURNDC,
        PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGW, PrintDlgW,
    },
};

pub fn print(window: &impl HasWindowHandle, name: &str, text: &str) -> io::Result<bool> {
    let handle = window.window_handle().map_err(io::Error::other)?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(io::Error::other("Окно Windows недоступно"));
    };

    // The dialog allocates its out parameters; Drop frees them on every exit path.
    let mut dialog = PrintDialog(unsafe { mem::zeroed() });
    dialog.0.lStructSize = mem::size_of::<PRINTDLGW>() as u32;
    dialog.0.hwndOwner = handle.hwnd.get() as _;
    dialog.0.Flags = PD_RETURNDC
        | PD_NOPAGENUMS
        | PD_NOSELECTION
        | PD_HIDEPRINTTOFILE
        | PD_USEDEVMODECOPIESANDCOLLATE;
    dialog.0.nCopies = 1;

    if unsafe { PrintDlgW(&mut dialog.0) } == 0 {
        let code = unsafe { CommDlgExtendedError() };
        return if code == 0 {
            Ok(false)
        } else {
            Err(io::Error::other(format!(
                "Ошибка диалога Windows (0x{code:X})"
            )))
        };
    }

    let dc = dialog.0.hDC;
    if dc.is_null() {
        return Err(io::Error::other("Windows не вернула устройство печати"));
    }

    print_to_device(dc, name, text, None)
}

fn print_to_device(dc: HDC, name: &str, text: &str, output: Option<&[u16]>) -> io::Result<bool> {
    // The selected printer determines the printable area and the DPI.
    let (dpi_x, dpi_y, width, height) = unsafe {
        (
            GetDeviceCaps(dc, LOGPIXELSX as i32),
            GetDeviceCaps(dc, LOGPIXELSY as i32),
            GetDeviceCaps(dc, HORZRES as i32),
            GetDeviceCaps(dc, VERTRES as i32),
        )
    };
    let (left, top) = (dpi_x / 2, dpi_y / 2);
    let text_width = width - 2 * left;
    let text_height = height - 2 * top;
    if dpi_x <= 0 || dpi_y <= 0 || text_width <= 0 || text_height <= 0 {
        return Err(io::Error::other(
            "Принтер вернул неподходящий размер страницы",
        ));
    }

    let font = PrintFont::new(dc, dpi_y)?;
    let mut metrics: TEXTMETRICW = unsafe { mem::zeroed() };
    check(
        unsafe { GetTextMetricsW(dc, &mut metrics) },
        "измерить шрифт",
    )?;
    let line_height = metrics.tmHeight + metrics.tmExternalLeading;
    if line_height <= 0 || text_height < line_height {
        return Err(io::Error::other("На странице нет места для строки текста"));
    }
    let page = Page {
        left,
        top,
        width: text_width,
        line_height,
        rows: text_height / line_height,
    };

    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let info = DOCINFOW {
        cbSize: mem::size_of::<DOCINFOW>() as i32,
        lpszDocName: name.as_ptr(),
        lpszOutput: output.map_or(ptr::null(), <[u16]>::as_ptr),
        lpszDatatype: ptr::null(),
        fwType: 0,
    };
    if unsafe { StartDocW(dc, &info) } <= 0 {
        if unsafe { GetLastError() } == ERROR_CANCELLED {
            return Ok(false);
        }
        return Err(io::Error::other("Не удалось начать задание печати"));
    }

    let result = print_pages(dc, &page, text)
        .and_then(|()| check(unsafe { EndDoc(dc) }, "завершить задание печати"));
    if result.is_err() {
        unsafe { AbortDoc(dc) };
    }
    drop(font);
    result.map(|()| true)
}

struct PrintDialog(PRINTDLGW);

impl Drop for PrintDialog {
    fn drop(&mut self) {
        unsafe {
            if !self.0.hDC.is_null() {
                DeleteDC(self.0.hDC);
            }
            if !self.0.hDevMode.is_null() {
                GlobalFree(self.0.hDevMode);
            }
            if !self.0.hDevNames.is_null() {
                GlobalFree(self.0.hDevNames);
            }
        }
    }
}

struct PrintFont {
    dc: HDC,
    font: windows_sys::Win32::Graphics::Gdi::HFONT,
    previous: windows_sys::Win32::Graphics::Gdi::HGDIOBJ,
}

impl PrintFont {
    fn new(dc: HDC, dpi: i32) -> io::Result<Self> {
        let font = unsafe {
            CreateFontW(
                -(11 * dpi / 72),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                u32::from(DEFAULT_CHARSET),
                0,
                0,
                0,
                0,
                windows_sys::w!("Segoe UI"),
            )
        };
        if font.is_null() {
            return Err(io::Error::other("Не удалось создать шрифт для печати"));
        }
        let previous = unsafe { SelectObject(dc, font) };
        if previous.is_null() {
            unsafe { DeleteObject(font) };
            return Err(io::Error::other("Не удалось выбрать шрифт для печати"));
        }
        Ok(Self { dc, font, previous })
    }
}

impl Drop for PrintFont {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.font);
        }
    }
}

struct Page {
    left: i32,
    top: i32,
    width: i32,
    line_height: i32,
    rows: i32,
}

fn print_pages(dc: HDC, page: &Page, text: &str) -> io::Result<()> {
    let mut row = 0;
    for line in text.split('\n') {
        let line = line
            .strip_suffix('\r')
            .unwrap_or(line)
            .replace('\t', "    ");
        let units: Vec<u16> = line.encode_utf16().collect();
        let mut remaining = units.as_slice();
        loop {
            if row == 0 {
                check(unsafe { StartPage(dc) }, "начать страницу")?;
                unsafe {
                    SetBkMode(dc, TRANSPARENT as i32);
                    SetTextColor(dc, 0);
                }
            }
            if !remaining.is_empty() {
                let count = fitting_prefix(dc, remaining, page.width)?;
                check(
                    unsafe {
                        TextOutW(
                            dc,
                            page.left,
                            page.top + row * page.line_height,
                            remaining.as_ptr(),
                            count as i32,
                        )
                    },
                    "вывести строку",
                )?;
                remaining = &remaining[count..];
            }
            row += 1;
            if row == page.rows {
                check(unsafe { EndPage(dc) }, "закончить страницу")?;
                row = 0;
            }
            if remaining.is_empty() {
                break;
            }
        }
    }
    if row != 0 {
        check(unsafe { EndPage(dc) }, "закончить страницу")?;
    }
    Ok(())
}

fn fitting_prefix(dc: HDC, text: &[u16], width: i32) -> io::Result<usize> {
    let length = i32::try_from(text.len()).map_err(io::Error::other)?;
    let mut fit = 0;
    let mut size = SIZE { cx: 0, cy: 0 };
    check(
        unsafe {
            GetTextExtentExPointW(
                dc,
                text.as_ptr(),
                length,
                width,
                &mut fit,
                ptr::null_mut(),
                &mut size,
            )
        },
        "измерить строку",
    )?;

    let mut fit = fit.clamp(0, length) as usize;
    if fit == text.len() {
        return Ok(fit);
    }
    // A surrogate pair must stay together when wrapping UTF-16 text.
    if (0xDC00..=0xDFFF).contains(&text[fit]) {
        fit = fit.saturating_sub(1);
    }
    if fit == 0 {
        return Err(io::Error::other("Строка не помещается на странице"));
    }

    let space = u16::from(b' ');
    let prefix = &text[..fit];
    if let Some(last_space) = prefix.iter().rposition(|&unit| unit == space)
        && prefix[..last_space].iter().any(|&unit| unit != space)
    {
        return Ok(last_space + 1);
    }
    Ok(fit)
}

fn check(result: i32, action: &str) -> io::Result<()> {
    if result > 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("Windows не удалось {action}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::windows::ffi::OsStrExt};
    use windows_sys::Win32::Graphics::Gdi::CreateDCW;

    #[test]
    #[ignore = "requires the Microsoft Print to PDF printer"]
    fn prints_a_multipage_document_to_pdf() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("test.pdf");
        let output: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();

        let mut device = PrintDialog(unsafe { mem::zeroed() });
        device.0.hDC = unsafe {
            CreateDCW(
                windows_sys::w!("WINSPOOL"),
                windows_sys::w!("Microsoft Print to PDF"),
                ptr::null(),
                ptr::null(),
            )
        };
        if device.0.hDC.is_null() {
            return Err(io::Error::last_os_error());
        }

        let text = ("Строка для проверки 📝. ".repeat(20) + "\r\n").repeat(60);
        assert!(print_to_device(
            device.0.hDC,
            "Проверка печати",
            &text,
            Some(&output)
        )?);
        let pdf = fs::read(path)?;
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(
            pdf.windows(b"/Type /Page".len())
                .filter(|key| *key == b"/Type /Page")
                .count()
                > 2
        );
        Ok(())
    }
}
