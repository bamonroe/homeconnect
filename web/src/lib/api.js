// Tiny same-origin API client. The JWT is kept in localStorage and sent as
// `Authorization: JWT <token>` (the scheme the backend expects).

const TOKEN_KEY = 'hc_token';
const USER_KEY = 'hc_user';

export function getToken() {
  return localStorage.getItem(TOKEN_KEY);
}
export function getUser() {
  try {
    return JSON.parse(localStorage.getItem(USER_KEY) || 'null');
  } catch {
    return null;
  }
}
export function setSession(token, user) {
  localStorage.setItem(TOKEN_KEY, token);
  localStorage.setItem(USER_KEY, JSON.stringify(user));
}
export function clearSession() {
  localStorage.removeItem(TOKEN_KEY);
  localStorage.removeItem(USER_KEY);
}

async function req(method, path, body) {
  const headers = {};
  const token = getToken();
  if (token) headers['Authorization'] = `JWT ${token}`;
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  const res = await fetch(path, {
    method,
    headers,
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  if (!res.ok) {
    let msg = `${res.status}`;
    try {
      const j = await res.json();
      if (j.error) msg = j.error;
    } catch {}
    const err = new Error(msg);
    err.status = res.status;
    throw err;
  }
  const ct = res.headers.get('content-type') || '';
  return ct.includes('application/json') ? res.json() : res.text();
}

async function form(path, fields) {
  const headers = { 'Content-Type': 'application/x-www-form-urlencoded' };
  const token = getToken();
  if (token) headers['Authorization'] = `JWT ${token}`;
  const res = await fetch(path, { method: 'POST', headers, body: new URLSearchParams(fields) });
  if (!res.ok) {
    let msg = `${res.status}`;
    try {
      const j = await res.json();
      if (j.error) msg = j.error;
    } catch {}
    throw new Error(msg);
  }
  return res.json();
}

export const api = {
  login: (username, password) => req('POST', '/v1/auth/login', { username, password }),
  me: () => req('GET', '/v1/me'),

  // User management (admin) + self password change.
  changeMyPassword: (current_password, new_password) =>
    req('POST', '/v1/me/password', { current_password, new_password }),
  listUsers: () => req('GET', '/v1/admin/users'),
  createUser: (username, password, email, is_admin) =>
    req('POST', '/v1/admin/users', { username, password, email, is_admin }),
  updateUser: (id, patch) => req('POST', `/v1/admin/users/${id}`, patch),
  deleteUser: (id) => req('DELETE', `/v1/admin/users/${id}`),
  setUserPassword: (id, password) => req('POST', `/v1/admin/users/${id}/password`, { password }),

  devices: () => req('GET', '/v1/me/devices'),
  myStats: () => req('GET', '/v1/me/stats'),
  myPaths: () => req('GET', '/v1/me/paths'),
  unpairedDevices: () => req('GET', '/v1/me/unpaired_devices'),
  onboardDefaults: () => req('GET', '/v1/onboard/defaults'),
  claim: (dongle) => req('POST', `/v1/devices/${dongle}/claim`),
  // Secure pair-token flow (the code the device shows). Accepts a raw token or
  // a full `...?pair=<token>` URL.
  pair: (tokenOrUrl) => {
    let tok = tokenOrUrl.trim();
    const m = tok.match(/[?&]pair=([^&]+)/);
    if (m) tok = decodeURIComponent(m[1]);
    return form('/v2/pilotpair', { pair_token: tok });
  },
  routes: (dongle, params = {}) => {
    const qs = new URLSearchParams(params).toString();
    return req('GET', `/v1/devices/${dongle}/routes_segments${qs ? `?${qs}` : ''}`);
  },
  // Media URLs (built so the browser can fetch directly, with the share sig).
  camM3u8: (fullname, cam = 'qcamera') =>
    `/v1/route/${encodeURIComponent(fullname)}/${cam}.m3u8`,
  // Pre-built stitched movies (single MP4 per camera, audio muxed in).
  routeMovies: (fullname) => req('GET', `/v1/route/${encodeURIComponent(fullname)}/movies`),
  routeInfo: (fullname) => req('GET', `/v1/route/${encodeURIComponent(fullname)}/info`),
  setRoutePublic: (fullname, isPublic) =>
    req('POST', `/v1/route/${encodeURIComponent(fullname)}/public`, { public: isPublic }),
  movieUrl: (fullname, cam) =>
    `/v1/route/${encodeURIComponent(fullname)}/movie/${cam}.mp4?sig=${getToken()}`,
  // Cut a time range out of a stitched movie (seconds from drive start).
  clipUrl: (fullname, cam, start, end) =>
    `/v1/route/${encodeURIComponent(fullname)}/clip?cam=${cam}&start=${start}&end=${end}&sig=${getToken()}`,
  // Whisper-generated subtitles for a drive (one WebVTT per route).
  routeSubs: (fullname) => req('GET', `/v1/route/${encodeURIComponent(fullname)}/subs`),
  subsUrl: (fullname) =>
    `/v1/route/${encodeURIComponent(fullname)}/subs.vtt?sig=${getToken()}`,
  // action: 'delete' (remove + stop auto-rebuild) or 'rebuild' (re-transcribe)
  subsAction: (fullname, action) =>
    req('POST', `/v1/route/${encodeURIComponent(fullname)}/subs`, { action }),
  // action: 'delete' (remove + stop auto-rebuild) or 'rebuild' (re-encode now)
  movieAction: (fullname, cam, action) =>
    req('POST', `/v1/route/${encodeURIComponent(fullname)}/movie/${cam}`, { action }),
  // The signed token to append to direct media/artifact fetches.
  sig: () => getToken(),
  // admin: subtitles (whisper)
  subsSettings: () => req('GET', '/v1/admin/subs'),
  setSubsSettings: (p) => req('POST', '/v1/admin/subs', p),
  rebuildSubs: () => req('POST', '/v1/admin/subs/rebuild'),
  // Speech enhancement applied to a drive's audio before it's muxed into a movie.
  denoiseSettings: () => req('GET', '/v1/admin/denoise'),
  setDenoiseSettings: (p) => req('POST', '/v1/admin/denoise', p),
  // admin: retention
  retention: () => req('GET', '/v1/admin/retention'),
  setRetention: (p) => req('POST', '/v1/admin/retention', p),
  runRetention: () => req('POST', '/v1/admin/retention/run'),
  // admin: transcode device
  transcode: () => req('GET', '/v1/admin/transcode'),
  setTranscode: (device) => req('POST', '/v1/admin/transcode', { device }),
  // road-camera calibration for the model overlay
  camCalib: () => req('GET', '/v1/admin/cam-calib'),
  setCamCalib: (c) => req('POST', '/v1/admin/cam-calib', c),
  // device settings (openpilot params over SSH)
  deviceParams: (dongle) => req('GET', `/v1/devices/${dongle}/params`),
  setDeviceParam: (dongle, key, value) => req('POST', `/v1/devices/${dongle}/params`, { key, value }),
  // driving-model selection (sunnypilot). index < 0 = revert to default model.
  deviceModel: (dongle) => req('GET', `/v1/devices/${dongle}/model`),
  setDeviceModel: (dongle, index) => req('POST', `/v1/devices/${dongle}/model`, { index }),
  // openpilot software updates on the device (car must be off)
  deviceUpdate: (dongle) => req('GET', `/v1/devices/${dongle}/update`),
  deviceUpdateAction: (dongle, body) => req('POST', `/v1/devices/${dongle}/update`, body),
  // homeconnect's patches to the device's sunnypilot code (re-checked on every connect)
  devicePatches: (dongle) => req('GET', `/v1/devices/${dongle}/patches`),
  devicePatchAction: (dongle, body) => req('POST', `/v1/devices/${dongle}/patches`, body),
  // settings backups of the device (sunnypilot settings, model, homeconnect setup)
  deviceBackups: (dongle) => req('GET', `/v1/devices/${dongle}/backups`),
  backupNow: (dongle) => req('POST', `/v1/devices/${dongle}/backups`),
  deviceBackup: (dongle, id) => req('GET', `/v1/devices/${dongle}/backups/${id}`),
  deleteBackup: (dongle, id) => req('DELETE', `/v1/devices/${dongle}/backups/${id}`),
  restoreBackup: (dongle, id, body) => req('POST', `/v1/devices/${dongle}/backups/${id}/restore`, body),
  restoreCode: (dongle, id) => req('POST', `/v1/devices/${dongle}/backups/${id}/restore-code`),
  // admin: automatic-sync on/off toggle + loop interval
  syncSettings: () => req('GET', '/v1/admin/sync'),
  setSync: (patch) => req('POST', '/v1/admin/sync', patch),
  // admin: movie-encoder on/off toggle + sweep interval
  encodingSettings: () => req('GET', '/v1/admin/encoding'),
  setEncoding: (patch) => req('POST', '/v1/admin/encoding', patch),
  reencodeMovies: () => req('POST', '/v1/admin/encoding/reencode'),
  // drive ignore rules (DNF: OR of AND-conditions on miles/minutes)
  ignoreRules: () => req('GET', '/v1/admin/ignore-rules'),
  setIgnoreRules: (rules) => req('POST', '/v1/admin/ignore-rules', { rules }),
  // sync queue counter (drives + files queued/in-flight)
  syncQueue: () => req('GET', '/v1/sync/queue'),
  // movie-encoder queue counter (movies left to build + current label)
  movieQueue: () => req('GET', '/v1/movies/queue'),
  // per-drive sync settings (override of the global default)
  routeSync: (fullname) => req('GET', `/v1/route/${encodeURIComponent(fullname)}/sync`),
  setRouteSync: (fullname, patch) => req('POST', `/v1/route/${encodeURIComponent(fullname)}/sync`, patch),
  // device sync (SSH pull). opts: { full: bool, route: '<ts>', types: ['fcamera',…] }
  sync: (dongle, { full = false, route, types } = {}) => {
    const p = new URLSearchParams();
    if (full) p.set('full', 'true');
    if (route) p.set('route', route);
    if (types && types.length) p.set('types', types.join(','));
    const qs = p.toString();
    return req('POST', `/v1/devices/${dongle}/sync${qs ? `?${qs}` : ''}`);
  },
  // manage data
  downloadUrl: (fullname, types) =>
    `/v1/route/${encodeURIComponent(fullname)}/download?types=${types.join(',')}&sig=${getToken()}`,
  // target: 'server' (default), 'device', or 'both'.
  deleteData: (fullname, types, target = 'server') =>
    req('POST', `/v1/route/${encodeURIComponent(fullname)}/delete`, { types, target }),
};
