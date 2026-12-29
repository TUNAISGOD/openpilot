"""Parallax V4.2.14 on the pinned 4.2.1 host. Weights, their two records, version strings and the optional map input change.

The driving graph and the r2 plan are the same files as before. Source: carrot 32af7d9ef2 (parallax_v4.npz, parallax_v4.json,
model_card.json, navinput.py, mapinput.py and the V4.2.12 -> V4.2.14 changes of heads/v4.py, runner.py and parallax_wire.py).
Neither policy ever supplies a map, so the head skips that term. The weights travel after the second plan half. They are too
large for the 2 MiB installer archive.
"""
PARALLAX = 'openpilot/selfdrive/modeld/parallax/'
HEADS = PARALLAX + 'heads/'
WIRE = 'third_party/jetlink/jetlink/parallax_wire.py'
WEIGHTS_FILE = HEADS + 'parallax_v4.npz'
WEIGHTS = (4656038, '9d7d0728e778b81c0b0a1ace2e61c86081c672a3d770d14cda9a0bacfca98fe6')
RECORDS = ('parallax_v4.json', 'model_card.json')
# New modules, byte for byte from the source commit. They do not exist in the 4.2.1 host.
ADDED = ('navinput.py', 'mapinput.py')
# Each old text must occur exactly once in the verified 4.2.1 file.
TRT = 'third_party/jetlink/jetlink/server/backends/trt/engine.py'
SESSION = 'third_party/jetlink/jetlink/server/session.py'
EDITS = {
  # R2 uses the standard host without split V8 plans. Its policy still
  # owns a worker and CUDA graph hooks. Close them after atomic detach and
  # before upstream engine.close(), heap release and the next load.
  SESSION: [('if px.V8 and loaded.policy is not None:', "if loaded.policy is not None and (px.V8 or hasattr(loaded.policy, 'close')):")],
  # The signed install probe still uses the original path. A serving host
  # consumes the immutable bytes it just hashed, without another open().
  TRT: [
    ('device: int | None = None):', 'device: int | None = None, *, verified_plan=None):'),
    ("    with open(plan_path, 'rb') as f:\n      plan = f.read()",
     "    if verified_plan is None:\n      with open(plan_path, 'rb') as f:\n        plan = f.read()\n    else:\n      plan = verified_plan()"),
  ],
  PARALLAX + '__init__.py': [('V4.2.1 (commaai/openpilot d31a4c8641)', 'V4.2.14 (commaai/openpilot 3b8ffce9ff)')],
  PARALLAX + 'runner.py': [
    ("    self.held = 0\n\n  def reset(self):\n    self.context.reset()\n",
     "    self.held = 0\n    self.nav = None  # the map input of the next forecast (navinput.encode), None = no map\n\n"
     "  def reset(self):\n    self.context.reset()\n    self.nav = None\n"),
    ("      kw['audio'] = audio\n",
     "      kw['audio'] = audio\n    if self.nav is not None and getattr(self.heads, 'has_nav', False):\n      kw['nav'] = self.nav\n"),
  ],
  HEADS + 'v4.py': [
    ('"""Parallax V4.2.1:', '"""Parallax V4.2.14:'),
    ('from ..audio import STEPS', 'from .. import mapinput, navinput\nfrom ..audio import STEPS'),
    ('NAME = "V4.2.1"', 'NAME = "V4.2.14"'),
    ('               "Hears the microphone.\\n" +\n',
     '               "Hears the microphone.\\n" +\n'
     '               "Reads the map around the car, and the route when there is one, when Navigation Alpha is on.\\n" +\n'),
    ('    self.has_audio = "audio.out.weight" in p\n',
     '    self.has_audio = "audio.out.weight" in p\n'
     '    # map input: present when the weights file carries nav.* weights; no map (navinput.py feature None) adds nothing\n'
     '    self.has_nav = "nav.out.weight" in p\n'),
    ('           lamp_history=None):\n    fc = self._fc\n', '           lamp_history=None, nav=None):\n    fc = self._fc\n'),
    ('      root = root + .10 * audio_read(self.params, "audio.", ask, audio[0], audio[1])\n',
     '      root = root + .10 * audio_read(self.params, "audio.", ask, audio[0], audio[1])\n'
     '    if self.has_nav and nav is not None:\n'
     '      root = root + mapinput.read(self.params, ask[0], nav)[None]\n'),
    ('              lamp_history=None):\n    """Return float32', '              lamp_history=None, nav=None):\n    """Return float32'),
    ('        raise ValueError("Invalid Parallax V4 lamp history")\n',
     '        raise ValueError("Invalid Parallax V4 lamp history")\n'
     '    if nav is not None:\n'
     '      nav = np.asarray(nav, dtype=np.float32)\n'
     '      if not self.has_nav or nav.shape != (navinput.FEATURE,) or not np.isfinite(nav).all():\n'
     '        raise ValueError("Invalid Parallax V4 map input")\n'),
    ('                       lamp_history=lamp_history).mean', '                       lamp_history=lamp_history, nav=nav).mean'),
  ],
  WIRE: [
    ("'carrot_parallax_v421_bsd'", "'carrot_parallax_v4214_bsd'"),
    ("'carrot_springbock_noo_v8_px421_bsd'", "'carrot_springbock_noo_v8_px4214_bsd'"),
    ('1a6d35942efb7add6a7ada28188f8328379e4dd79c9313d71a7515affcdf6ee5', WEIGHTS[1]),
    ("'Parallax V4.2.1 weights", "'Parallax V4.2.14 weights"),
    ('# V4.2.1 forecasts', '# V4.2.14 forecasts'),
    ('      # after Springbock has returned its validated, unmodified camera row.\n',
     '      # after Springbock has returned its validated, unmodified camera row.\n'
     '      # NOO route data is not a Navigation Alpha feature. Use the official no-map path.\n'
     '      self.runner.nav = None\n'),
  ],
}
HASHES = {
  SESSION: '86b39c5b55e562586465f3e6b52dcced6da3d6f80e1b02c68371aa74b3166482',
  TRT: '3cb14f80fb704917314a2ab712eb2288b4e4f9ee8abf1e9984e5c6d5255a3935',
  PARALLAX + '__init__.py': '979d411972bfd7fb2f57626ed612b4caa7578d582392b2a921c4f9dad0377545',
  PARALLAX + 'runner.py': '4f37ffbce930bec4dbeacd898848331351f7d1778f333a159d30702e2ef63bd2',
  HEADS + 'v4.py': '455354014154ec74394f79cf66f2d11e46216e3523cac32a6e711e5221ce0452',
  PARALLAX + 'navinput.py': 'c31be0577ef435644d716281d67ae256699940da86a3e06c82b41ec56eed4326',
  PARALLAX + 'mapinput.py': '0f5a535bf48744b03643c3f1b1cd0c77b070a9c5b3ec57039d12a17d40f02ea3',
  WEIGHTS_FILE: WEIGHTS[1],
  HEADS + 'parallax_v4.json': '9da2631b9f0310ee9e122b4278d01c1891ce54872e187cc068e1a421f38fff25',
  HEADS + 'model_card.json': '9cd6c5e3204e2e910a82c087a847b1131e1a894ec11648c770049dc148771255',
  WIRE: '6653c231b887184e9d2d9345215901df35bd1649ef50bf5a7119842e10e2ed0d',
}
