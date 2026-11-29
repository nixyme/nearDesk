Name:       rustdesk
Version:    1.5.0
Release:    0
Summary:    RPM package
License:    GPL-3.0
URL:        https://rustdesk.com
Vendor:     rustdesk <info@rustdesk.com>
Requires:   gtk3 libxcb libXfixes alsa-lib libva2 gstreamer1-plugins-base
Recommends: libayatana-appindicator-gtk3 libxdo

# https://docs.fedoraproject.org/en-US/packaging-guidelines/Scriptlets/

%description
The best open-source remote desktop client software, written in Rust.

%prep
# we have no source, so nothing here

%build
# we have no source, so nothing here

%global __python %{__python3}

%install
mkdir -p %{buildroot}/usr/bin/
mkdir -p %{buildroot}/usr/share/rustdesk/
mkdir -p %{buildroot}/usr/share/rustdesk/files/
mkdir -p %{buildroot}/usr/share/icons/hicolor/256x256/apps/
mkdir -p %{buildroot}/usr/share/icons/hicolor/scalable/apps/
install -m 755 $HBB/target/release/rustdesk %{buildroot}/usr/bin/rustdesk
install $HBB/libsciter-gtk.so %{buildroot}/usr/share/rustdesk/libsciter-gtk.so
install -Dm 755 "$HBB/res/linux-service-lifecycle" "%{buildroot}/usr/share/rustdesk/files/linux-service-lifecycle"
install -Dm 644 "$HBB/res/rustdesk.service" "%{buildroot}/usr/lib/systemd/system/rustdesk.service"
install $HBB/res/128x128@2x.png %{buildroot}/usr/share/icons/hicolor/256x256/apps/rustdesk.png
install $HBB/res/scalable.svg %{buildroot}/usr/share/icons/hicolor/scalable/apps/rustdesk.svg
install -Dm 644 "$HBB/res/rustdesk.desktop" "%{buildroot}/usr/share/applications/rustdesk.desktop"
install -Dm 644 "$HBB/res/rustdesk-link.desktop" "%{buildroot}/usr/share/applications/rustdesk-link.desktop"

%files
/usr/share/rustdesk/files/linux-service-lifecycle
/usr/bin/rustdesk
/usr/share/rustdesk/libsciter-gtk.so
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
