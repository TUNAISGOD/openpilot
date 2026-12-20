# AGNOS 20.8 ARM64 runtime

The bundled FFmpeg build needs libx264.so.164. This is the unmodified library
from Ubuntu Noble arm64, compressed with xz -6. Install into rust/bin/lib only.
The source and license are included. Verify the source files with
`(cd x264-source && sha256sum -c sums)`.

Ubuntu archive (Noble universe, verified against signed InRelease and Packages)
https://ports.ubuntu.com/ubuntu-ports/pool/universe/x/x264/libx264-164_0.164.3108+git31e19f9-1_arm64.deb

Deb SHA-256 3c39d6d99faab1bc07178f0ad64512e8c7301329d24458d7538a28890fd044a2
Library SHA-256 86f6821f969333395981f782145b102821462f635d9913903b4c7bd27850b491
