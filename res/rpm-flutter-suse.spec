Name:       rustdesk
Version:    1.5.0
Release:    0
Summary:    RPM package
License:    GPL-3.0
URL:        https://rustdesk.com
Vendor:     rustdesk <info@rustdesk.com>
Requires:   gtk3 libxcb1 libXfixes3 alsa-utils libXtst6 libva2 gstreamer-plugins-base gstreamer-plugin-pipewire
Recommends: libayatana-appindicator3-1 xdotool
Provides:   libdesktop_drop_plugin.so()(64bit), libdesktop_multi_window_plugin.so()(64bit), libfile_selector_linux_plugin.so()(64bit), libflutter_custom_cursor_plugin.so()(64bit), libflutter_linux_gtk.so()(64bit), libscreen_retriever_plugin.so()(64bit), libtray_manager_plugin.so()(64bit), liburl_launcher_linux_plugin.so()(64bit), libwindow_manager_plugin.so()(64bit), libwindow_size_plugin.so()(64bit), libtexture_rgba_renderer_plugin.so()(64bit)

# https://docs.fedoraproject.org/en-US/packaging-guidelines/Scriptlets/

%description
The best open-source remote desktop client software, written in Rust.

%prep
# we have no source, so nothing here

%build
# we have no source, so nothing here

# %global __python %{__python3}

%install

mkdir -p "%{buildroot}/usr/share/rustdesk" && cp -r ${HBB}/flutter/build/linux/x64/release/bundle/* -t "%{buildroot}/usr/share/rustdesk"
mkdir -p "%{buildroot}/usr/bin"
install -Dm 755 "$HBB/res/linux-service-lifecycle" "%{buildroot}/usr/share/rustdesk/files/linux-service-lifecycle"
ln -s /usr/share/rustdesk/rustdesk "%{buildroot}/usr/bin/rustdesk"
install -Dm 644 "$HBB/res/rustdesk.service" "%{buildroot}/usr/lib/systemd/system/rustdesk.service"
install -Dm 644 "$HBB/res/rustdesk.desktop" "%{buildroot}/usr/share/applications/rustdesk.desktop"
install -Dm 644 "$HBB/res/rustdesk-link.desktop" "%{buildroot}/usr/share/applications/rustdesk-link.desktop"
install -Dm 644 $HBB/res/128x128@2x.png "%{buildroot}/usr/share/icons/hicolor/256x256/apps/rustdesk.png"
install -Dm 644 $HBB/res/scalable.svg "%{buildroot}/usr/share/icons/hicolor/scalable/apps/rustdesk.svg"

%files
/usr/bin/rustdesk
/usr/share/rustdesk/*
/usr/lib/systemd/system/rustdesk.service
/usr/share/icons/hicolor/256x256/apps/rustdesk.png
/usr/share/icons/hicolor/scalable/apps/rustdesk.svg
/usr/share/applications/rustdesk.desktop
/usr/share/applications/rustdesk-link.desktop

%changelog
# let's skip this for now

%post
set -e
if [ "$1" -eq 1 ]; then
    /usr/share/rustdesk/files/linux-service-lifecycle install rpm
else
    /usr/share/rustdesk/files/linux-service-lifecycle upgrade rpm
fi
update-desktop-database

%preun
set -e
if [ "$1" -eq 0 ]; then
    /usr/share/rustdesk/files/linux-service-lifecycle remove rpm
fi

%postun
if [ "$1" -eq 0 ]; then
    if [ -d /run/systemd/system ]; then systemctl daemon-reload; fi
    update-desktop-database
fi
