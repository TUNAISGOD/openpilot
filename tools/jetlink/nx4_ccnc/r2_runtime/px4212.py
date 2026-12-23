"""Parallax V4.2.12 on the pinned 4.2.1 host. Only weights, their two records and version strings change.

The driving graph and the r2 plan are the same files as before. Source: carrot e24ba687d4 (parallax_v4.npz, parallax_v4.json,
model_card.json). The weights travel after the second plan half. They are too large for the 2 MiB installer archive.
"""
PARALLAX = 'openpilot/selfdrive/modeld/parallax/'
HEADS = PARALLAX + 'heads/'
WIRE = 'third_party/jetlink/jetlink/parallax_wire.py'
WEIGHTS_FILE = HEADS + 'parallax_v4.npz'
WEIGHTS = (3276662, '87cc950f9617258caadd604877825bb8a884b82c183e5b4cdcc4d4ec0a6cfca5')
RECORDS = ('parallax_v4.json', 'model_card.json')
# Each old text must occur exactly once in the verified 4.2.1 file.
EDITS = {
  PARALLAX + '__init__.py': [('V4.2.1 (commaai/openpilot d31a4c8641)', 'V4.2.12 (commaai/openpilot 31fd80a6fb)')],
  HEADS + 'v4.py': [('"""Parallax V4.2.1:', '"""Parallax V4.2.12:'), ('NAME = "V4.2.1"', 'NAME = "V4.2.12"')],
  WIRE: [
    ("'carrot_parallax_v421_bsd'", "'carrot_parallax_v4212_bsd'"),
    ("'carrot_springbock_noo_v8_px421_bsd'", "'carrot_springbock_noo_v8_px4212_bsd'"),
    ('1a6d35942efb7add6a7ada28188f8328379e4dd79c9313d71a7515affcdf6ee5', WEIGHTS[1]),
    ("'Parallax V4.2.1 weights", "'Parallax V4.2.12 weights"),
    ('# V4.2.1 forecasts', '# V4.2.12 forecasts'),
  ],
}
HASHES = {
  PARALLAX + '__init__.py': '69d5b2376201e2ef6ec25364029d6dcdfedfd393686226dd280e7d0cbe892152',
  HEADS + 'v4.py': 'f26763fdf2b6955b8c0d06e4a4a193fad9d6b048010a3dc5279703ec2e30468b',
  WEIGHTS_FILE: WEIGHTS[1],
  HEADS + 'parallax_v4.json': 'bd9ec340a845ded0c1a3e297dc553ab90f3503e2053f7dd977a4b9f0b2c3a906',
  HEADS + 'model_card.json': 'ff452e725f3be68264d4f1948d720a287d304ad636d5fb4813aaf8efbef86d73',
  WIRE: '205eaed00b99812f6cec30d3233bac37287be4d98d8b4d3976486cac7da1a721',
}
