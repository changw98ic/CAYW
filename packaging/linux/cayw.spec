Name: cayw
Version: %{cayw_version}
Release: 1
Summary: CAYW native agent runtime with terminal and web clients
License: Apache-2.0
URL: https://github.com/changw98ic/CAYW
Requires: ca-certificates

# Package prebuilt executables without stripping or splitting their debug data.
%global debug_package %{nil}
%global __strip /usr/bin/true
%global _build_id_links none

%description
CAYW is a Rust-native agent runtime with a command line, a terminal UI,
a local web UI and a separate IPC client.

%install
mkdir -p "%{buildroot}"
cp -a "%{cayw_payload}/." "%{buildroot}/"

%files
/usr/bin/cayw
/usr/bin/cayw-client
/usr/bin/cayw-tui
/usr/bin/cayw-webui
%dir /usr/share/doc/cayw
%dir /usr/share/doc/cayw/third-party
%license /usr/share/doc/cayw/LICENSE
%license /usr/share/doc/cayw/third-party/*
%license /usr/share/doc/cayw/THIRD-PARTY-NOTICES
/usr/share/doc/cayw/BUILD.json
