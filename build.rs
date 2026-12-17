// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

fn main() {
    // Embed the icon and version info into the Windows executable.
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/logo.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/logo.ico");
        res.compile().expect("failed to compile Windows resources");
    }
}
