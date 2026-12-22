"""Parallax V4.2.9 on the pinned 4.2.1 host. Only weights, their two records and version strings change.

The driving graph and the r2 plan are the same files as before. Source: carrot 09de0401d8 (parallax_v4.npz, parallax_v4.json,
model_card.json). The weights travel after the second plan half. They are too large for the 2 MiB installer archive.
"""
PARALLAX = 'openpilot/selfdrive/modeld/parallax/'
HEADS = PARALLAX + 'heads/'
WIRE = 'third_party/jetlink/jetlink/parallax_wire.py'
WEIGHTS_FILE = HEADS + 'parallax_v4.npz'
WEIGHTS = (3276662, 'c32f37ca468e6000f88f5de090e825fc431071407c3c1decb00b705806f7b9b8')
RECORDS = ('parallax_v4.json', 'model_card.json')
# Each old text must occur exactly once in the verified 4.2.1 file.
EDITS = {
  PARALLAX + '__init__.py': [('V4.2.1 (commaai/openpilot d31a4c8641)', 'V4.2.9 (commaai/openpilot 2617789f65)')],
  HEADS + 'v4.py': [('"""Parallax V4.2.1:', '"""Parallax V4.2.9:'), ('NAME = "V4.2.1"', 'NAME = "V4.2.9"')],
  WIRE: [
    ("'carrot_parallax_v421_bsd'", "'carrot_parallax_v429_bsd'"),
    ("'carrot_springbock_noo_v8_px421_bsd'", "'carrot_springbock_noo_v8_px429_bsd'"),
    ('1a6d35942efb7add6a7ada28188f8328379e4dd79c9313d71a7515affcdf6ee5', WEIGHTS[1]),
    ("'Parallax V4.2.1 weights", "'Parallax V4.2.9 weights"),
    ('# V4.2.1 forecasts', '# V4.2.9 forecasts'),
  ],
}
HASHES = {
  PARALLAX + '__init__.py': 'c2521e8641f2884fc9576ebb934de6f01052e53959ed0d99ec3bb8d49dd2c88a',
  HEADS + 'v4.py': 'f100b453c6e6294bbaed9fa7fcdea25f6221a9fbc1e527121416d28285a9dfb8',
  WEIGHTS_FILE: WEIGHTS[1],
  HEADS + 'parallax_v4.json': '464470792e5e2712096440fedccbd86303fa489196eb0376dd79e9b5bd5133f2',
  HEADS + 'model_card.json': 'e266511a5507458f6f102b7242b64d47164c3d2754ffad01e61e64b77b453f7e',
  WIRE: '2f7f1d316127f3b392e800a188f47a40cfda4bed91c84b5edad17206f48a3467',
}
