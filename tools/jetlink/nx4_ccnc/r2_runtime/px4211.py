"""Parallax V4.2.11 on the pinned 4.2.1 host. Only weights, their two records and version strings change.

The driving graph and the r2 plan are the same files as before. Source: carrot cebfcc53bf (parallax_v4.npz, parallax_v4.json,
model_card.json). The weights travel after the second plan half. They are too large for the 2 MiB installer archive.
"""
PARALLAX = 'openpilot/selfdrive/modeld/parallax/'
HEADS = PARALLAX + 'heads/'
WIRE = 'third_party/jetlink/jetlink/parallax_wire.py'
WEIGHTS_FILE = HEADS + 'parallax_v4.npz'
WEIGHTS = (3276662, '131ceca47292fd5089f25c9152b16e0a2f48c8cbd3cde3bba034a31b74c2bde5')
RECORDS = ('parallax_v4.json', 'model_card.json')
# Each old text must occur exactly once in the verified 4.2.1 file.
EDITS = {
  PARALLAX + '__init__.py': [('V4.2.1 (commaai/openpilot d31a4c8641)', 'V4.2.11 (commaai/openpilot 2b6d516dbb)')],
  HEADS + 'v4.py': [('"""Parallax V4.2.1:', '"""Parallax V4.2.11:'), ('NAME = "V4.2.1"', 'NAME = "V4.2.11"')],
  WIRE: [
    ("'carrot_parallax_v421_bsd'", "'carrot_parallax_v4211_bsd'"),
    ("'carrot_springbock_noo_v8_px421_bsd'", "'carrot_springbock_noo_v8_px4211_bsd'"),
    ('1a6d35942efb7add6a7ada28188f8328379e4dd79c9313d71a7515affcdf6ee5', WEIGHTS[1]),
    ("'Parallax V4.2.1 weights", "'Parallax V4.2.11 weights"),
    ('# V4.2.1 forecasts', '# V4.2.11 forecasts'),
  ],
}
HASHES = {
  PARALLAX + '__init__.py': '07d4fc02f9362fbad0e8aef5ae338a3044d3c39bd6c2434a2018925ea4ef66c6',
  HEADS + 'v4.py': '25e2efea0a9e3b505efa4eedb30fc0c101a7e4ca0ebfcf4e98d2473bb2e5e115',
  WEIGHTS_FILE: WEIGHTS[1],
  HEADS + 'parallax_v4.json': '0c1b1015a6a05d2f12e903a369d0a58068862fafecf8084f975e7e975f5bf2f1',
  HEADS + 'model_card.json': 'df658e792709320651aa3d697b9e2f267552dcb75fb5d9b3b6ea7b25511db566',
  WIRE: '78be20e02a3348c2edc88d993c1af93ec5bfe637959c361ed7dc6176a870b9a4',
}
