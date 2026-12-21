// Private disposable guest only. Run in the task's isolated network namespace.
// Never put account material, item paths, response bodies or tokens in a trace.
import { randomBytes, randomUUID, createHash } from 'node:crypto';
import { readFileSync, writeFileSync, mkdirSync, lstatSync, realpathSync, openSync, readSync, closeSync } from 'node:fs';
import { hostname } from 'node:os';
import { spawnSync } from 'node:child_process';
import { setTimeout as wait } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

const root = '/srv/cvl-pilot';
const state = root + '/private';
const server = 'http://127.0.0.1:8096';
const client = 'MediaBrowser Client="Canaveral", Device="Linux lab", DeviceId="canaveral-local-check", Version="1.0"';
const username = 'canaveral';
let access;
let stage = 'preflight';
const need = (condition, label) => { if (!condition) throw new Error(label); };
function owner(path, mode, dir = false) {
  const stat = lstatSync(path);
  need((dir ? stat.isDirectory() : stat.isFile()) && stat.uid === 0 && stat.gid === 0 &&
    (stat.mode & 0o7777) === mode && realpathSync(path) === path, 'ownership');
}
function write(file, value) {
  writeFileSync(state + '/' + file, value, { flag: 'wx', mode: 0o600 });
}
function read(file) {
  const path = state + '/' + file;
  owner(path, 0o600);
  return readFileSync(path, 'utf8');
}
export function localEndpoint(path) {
  const url = new URL(path, server);
  need(url.origin === server && !url.search && !url.hash && !url.username && !url.password, 'URL');
  return url;
}
async function request(path, { method = 'GET', body, query, headers, binary = false, timeout = 20_000 } = {}) {
  const url = localEndpoint(path);
  if (query) url.search = new URLSearchParams(query);
  const auth = access ? client + ', Token="' + access + '"' : client;
  const response = await fetch(url, { method, headers: { Authorization: auth,
    ...(body && { 'Content-Type': 'application/json' }), ...headers },
    body: body && JSON.stringify(body), signal: AbortSignal.timeout(timeout), redirect: 'error' });
  if (!response.ok) {
    await response.body?.cancel();
    throw new Error('HTTP ' + response.status);
  }
  if (binary) return response;
  const value = await response.text();
  if (path === '/health') return value;
  return value ? JSON.parse(value) : undefined;
}
const post = (path, body, query) => request(path, { method: 'POST', body, query });
async function startup(info) {
  need(info.StartupWizardCompleted === false, 'already configured');
  mkdirSync(state, { mode: 0o700 });
  owner(state, 0o700, true);
  const password = randomBytes(30).toString('base64url');
  write('admin', password);
  write('server', info.Id);
  stage = 'locale';
  const config = await request('/Startup/Configuration');
  await post('/Startup/Configuration', { ...config, ServerName: 'Canaveral', UICulture: 'en-US',
    MetadataCountryCode: 'NL', PreferredMetadataLanguage: 'en' });
  stage = 'initial account';
  await request('/Startup/User');
  await post('/Startup/User', { Name: username, Password: password });
  stage = 'local access';
  await post('/Startup/RemoteAccess', { EnableRemoteAccess: false });
  stage = 'finish startup';
  await post('/Startup/Complete');
  const current = await request('/System/Info/Public');
  need(current.StartupWizardCompleted === true && current.Id === info.Id, 'wizard still pending');
}
async function library(kind) {
  stage = 'library status';
  const locations = { movies: ['/media/movies', 'Movies', 'movies'], series: ['/media/series', 'Shows', 'tvshows'] };
  const [path, name, collectionType] = locations[kind];
  const list = () => request('/Library/VirtualFolders');
  const matches = f => f.Name === name && f.CollectionType === collectionType &&
    f.Locations?.length === 1 && f.Locations[0] === path;
  if (kind === 'series') {
    const tasks = await request('/ScheduledTasks');
    need(!tasks.some(task => task.Key === 'RefreshLibrary' && task.State === 'Running'), 'wait for current scan');
  }
  const before = await list();
  const added = !before.some(matches);
  if (added) {
    need(!before.some(f => f.Name === name || f.Locations?.includes(path)), 'different library');
    stage = 'library add';
    await request('/Library/VirtualFolders', { method: 'POST', timeout: 120_000, body: { LibraryOptions: {
      Enabled: true, PathInfos: [{ Path: path }], EnableRealtimeMonitor: false, EnableInternetProviders: false,
      SaveLocalMetadata: false, SaveSubtitlesWithMedia: false, SaveLyricsWithMedia: false,
      EnableChapterImageExtraction: false, EnableTrickplayImageExtraction: false,
      ExtractChapterImagesDuringLibraryScan: false, ExtractTrickplayImagesDuringLibraryScan: false,
      TypeOptions: (kind === 'movies' ? ['Movie'] : ['Series', 'Season', 'Episode'])
        .map(Type => ({ Type, MetadataFetchers: [], ImageFetchers: [], SimilarItemProviders: [] })),
      EnableLUFSScan: false, MetadataSavers: [], SubtitleDownloadLanguages: [], AutomaticRefreshIntervalDays: 0,
    } }, query: { name, collectionType, refreshLibrary: 'false' } });
  }
  stage = 'library read-back';
  let saved;
  for (let i = 0; i < 30; ++i) {
    saved = (await list()).find(matches);
    if (saved?.LibraryOptions) break;
    await wait(1000);
  }
  need(saved && saved.LibraryOptions?.EnableRealtimeMonitor === false &&
    saved.LibraryOptions?.EnableInternetProviders === false &&
    saved.LibraryOptions?.SaveLocalMetadata === false, 'wrong library');
  if (added) await post('/Library/Refresh');
  console.log('library=' + kind + ' read_only=true local_scan=true');
}
export function checkRange(response, start, length, size) {
  need(Number.isSafeInteger(size) && start >= 0 && length > 0 && start + length <= size, 'range bounds');
  need(response.status === 206 && Number(response.headers.get('Content-Length')) === length &&
    response.headers.get('Content-Range') === 'bytes ' + start + '-' + (start + length - 1) + '/' + size,
  'range response');
}
export function checkResume(saved, generation, movie, position, userData, resume) {
  need(/^[1-9]\d*$/.test(generation) && /^[1-9]\d*$/.test(saved.generation) &&
    Number(generation) > Number(saved.generation) && saved.id === movie.Id &&
    saved.ticks === position && position > 0 && userData.PlaybackPositionTicks === saved.ticks,
  'no persisted resume point');
  need(resume.Items.some(item => item.Id === movie.Id && item.UserData?.PlaybackPositionTicks === position),
    'missing from resume list');
}
function decoded(bytes) {
  // No API credentials, private paths or service output reach another process.
  const result = spawnSync('/usr/bin/ffmpeg', ['-nostdin', '-v', 'error', '-threads', '1',
    '-protocol_whitelist', 'pipe', '-i', 'pipe:0', '-map', '0:v:0', '-frames:v', '3', '-an',
    '-f', 'framemd5', '-'], { input: bytes, timeout: 30_000, maxBuffer: 128 << 10 });
  return result.status === 0 && result.stdout.toString().split('\n').filter(line => /^0,/.test(line)).length === 3;
}
function itemPath(movie) {
  const local = root + movie.Path;
  need(movie.Path.startsWith('/media/movies/') && realpathSync(local) === local &&
    lstatSync(local).isFile(), 'media path');
  return local;
}
async function range(movie, source, start, length) {
  stage = start ? 'seeked bytes' : 'stream start';
  const end = start + length - 1;
  const response = await request('/Videos/' + movie.Id + '/stream', { binary: true,
    query: { static: true, mediaSourceId: source.Id },
    headers: { Range: 'bytes=' + start + '-' + end } });
  const path = itemPath(movie);
  checkRange(response, start, length, lstatSync(path).size);
  const bytes = Buffer.from(await response.arrayBuffer());
  need(bytes.length === length, 'partial range');
  const fd = openSync(path, 'r');
  try {
    const direct = Buffer.alloc(length);
    let offset = 0;
    while (offset < length) {
      const cursor = readSync(fd, direct, offset, length - offset, start + offset);
      need(cursor > 0, 'media ended');
      offset += cursor;
    }
    need(direct.equals(bytes), 'different bytes');
  } finally { closeSync(fd); }
  return bytes;
}
async function playback(mode, userId) {
  need(['play', 'resume', 'transcode'].includes(mode), 'unknown mode');
  const generation = readFileSync(root + '/run/running', 'utf8').trim();
  const marker = 'view';
  if (mode === 'play') {
    try { lstatSync(state + '/' + marker); throw new Error('test already recorded'); }
    catch (error) { if (error.code !== 'ENOENT') throw error; }
  }
  const saved = mode === 'play' ? null : JSON.parse(read(marker));
  stage = 'select local source';
  let movie;
  if (saved) {
    movie = await request('/Items/' + saved.id, { query: { userId } });
    need(movie.Id === saved.id, 'item changed');
  } else {
    const initial = await request('/Items', { query: { userId, Recursive: true,
      IncludeItemTypes: 'Movie', Fields: 'Path,MediaSources,MediaStreams', Limit: 400 } });
    const usable = initial.Items.filter(item => item.Path?.startsWith('/media/movies/') &&
      item.RunTimeTicks >= 1800 * 10_000_000 && item.MediaSources?.[0]?.Size > (32 << 20) &&
      item.MediaSources[0].MediaStreams?.some(s => s.Type === 'Video' && s.Codec === 'h264'));
    // Prefer a streamable header and bounded decoder load.
    movie = usable.sort((a, b) => a.MediaSources[0].Size - b.MediaSources[0].Size)
      .find(item => item.Path.toLowerCase().endsWith('.mkv')) ?? usable[0];
    need(movie, 'no test item');
  }
  stage = 'playback information';
  const info = await request('/Items/' + movie.Id + '/PlaybackInfo', { query: { userId } });
  const source = info.MediaSources[0];
  need(source?.Id && source.Path === movie.Path, 'wrong play source');
  const data = () => request('/UserItems/' + movie.Id + '/UserData', { query: { userId } });
  if (mode === 'transcode') return transcode(movie, source);
  const position = Math.floor(movie.RunTimeTicks * 0.3);
  const size = lstatSync(itemPath(movie)).size;
  if (mode === 'resume') {
    stage = 'persisted watch position';
    const resume = await request('/UserItems/Resume', { query: { userId, limit: 50, enableUserData: true } });
    checkResume(saved, generation, movie, position, await data(), resume);
  }
  const bytes = await range(movie, source, 0, 8 << 20);
  stage = 'decode original stream';
  need(decoded(bytes), 'no decoded frames');
  const part = await range(movie, source, Math.floor(size / 2), 128 << 10);
  const segment = createHash('sha256').update(part).digest('hex');
  if (mode === 'resume') {
    stage = 'verify saved source';
    need(saved.segment === segment, 'source changed');
    console.log('resume=verified generation=replaced decoded=3 ranges=2');
    return;
  }
  const session = { ItemId: movie.Id, MediaSourceId: source.Id, PlayMethod: 'DirectPlay',
    PlaySessionId: info.PlaySessionId || randomUUID().replaceAll('-', ''), CanSeek: true };
  stage = 'record playback';
  await post('/Sessions/Playing', { ...session, PositionTicks: 0 });
  await post('/Sessions/Playing/Progress', { ...session, PositionTicks: position, IsPaused: true });
  await post('/Sessions/Playing/Stopped', { ...session, PositionTicks: position, Failed: false });
  stage = 'read saved position';
  need((await data()).PlaybackPositionTicks === position, 'missing progress');
  write(marker, JSON.stringify({ generation, id: movie.Id, ticks: position, segment }));
  console.log('direct_stream=verified decoded=3 ranges=2 range_match=true position_saved=true');
}

async function transcode(movie, source) {
  stage = 'request software transcode';
  const position = Math.floor(movie.RunTimeTicks * 0.3);
  const response = await request('/Videos/' + movie.Id + '/stream.ts', { binary: true, timeout: 55_000,
    query: { mediaSourceId: source.Id, static: false, deviceId: 'canaveral-local-check',
      playSessionId: randomUUID().replaceAll('-', ''), videoCodec: 'h264', audioCodec: 'aac',
      allowVideoStreamCopy: false, allowAudioStreamCopy: false, enableAutoStreamCopy: false,
      maxWidth: 480, maxHeight: 270, maxFramerate: 25, cpuCoreLimit: 2,
      videoBitRate: 550000, audioBitRate: 64000, startTimeTicks: position } });
  stage = 'read software transcode';
  const reader = response.body.getReader();
  let length = 0;
  const chunks = [];
  try {
    while (length < 320 * 1024) {
      const { done, value } = await reader.read();
      if (done) break;
      chunks.push(value);
      length += value.length;
    }
  } finally { await reader.cancel(); }
  const bytes = Buffer.concat(chunks);
  stage = 'check transcoded size';
  const ffprobe = spawnSync('/usr/bin/ffprobe', ['-v', 'error', '-protocol_whitelist', 'pipe',
    '-select_streams', 'v:0', '-show_entries', 'stream=codec_name,width,height', '-of', 'json',
    '-i', 'pipe:0'], { input: bytes, timeout: 20_000 });
  need(ffprobe.status === 0, 'media inspection');
  const video = JSON.parse(ffprobe.stdout).streams[0];
  const original = source.MediaStreams.find(s => s.Type === 'Video');
  need(video.codec_name === 'h264' && video.width <= 480 && video.height <= 270 &&
    video.width < original.Width && video.height < original.Height, 'unchanged video');
  stage = 'decode software transcode';
  need(decoded(bytes), 'no transcoded frames');
  console.log('software_transcode=verified decoded=3 start=30% bounded_output=true');
}

async function main(mode, optIn) {
  need(['status', 'init', 'authorize', 'movies', 'series', 'play', 'resume', 'transcode'].includes(mode), 'unknown operation');
  need(optIn === 'disposable-guest' && process.argv.length === 4 && process.getuid() === 0 &&
    /^lima-cvl-lab-(jf|vol-c)$/.test(hostname()), 'guest only');
  process.umask(0o077);
  owner('/etc/canaveral-lab-guest', 0o600);
  need(lstatSync('/etc/canaveral-lab-guest').size === 0, 'marker');
  owner(root, 0o700, true);
  owner(root + '/run/running', 0o600);
  const mount = spawnSync('findmnt', ['-rnM', root + '/media', '-o', 'VFS-OPTIONS'], { encoding: 'utf8' });
  need(mount.status === 0 && ['ro', 'nodev', 'nosuid', 'noexec'].every(f => mount.stdout.trim().split(',').includes(f)), 'media mount');
  stage = 'startup check';
  need(await request('/health') === 'Healthy', 'unhealthy');
  const info = await request('/System/Info/Public');
  need(typeof info.Id === 'string' && info.Id.length > 0, 'server identity');
  if (mode === 'init') await startup(info);
  owner(state, 0o700, true);
  need(read('server') === info.Id, 'server changed');
  stage = 'sign in';
  const session = await post('/Users/AuthenticateByName', { Username: username, Pw: read('admin') });
  access = session.AccessToken;
  need(access && session.User?.Policy?.IsAdministrator, 'sign in failed');
  const userId = session.User.Id;
  try {
    if (mode === 'authorize') {
      // Only the owner on the guest's management channel can approve a
      // request. The code comes from stdin and never enters process arguments.
      stage = 'Quick Connect';
      const code = readFileSync(0, 'utf8').trim();
      need(/^\d{6}$/.test(code), 'invalid code');
      need(await post('/QuickConnect/Authorize', undefined, { code, userId }) === true, 'approval failed');
      console.log('Jellyfin approved this device.');
    } else if (['init', 'status'].includes(mode)) {
      stage = 'check service';
      const counts = await request('/Items/Counts', { query: { userId } });
      console.log('health=Healthy admin=verified movies=%d episodes=%d', counts.MovieCount, counts.EpisodeCount);
    } else if (['movies', 'series'].includes(mode)) {
      await library(mode);
    } else {
      await playback(mode, userId);
    }
  } finally {
    await post('/Sessions/Logout');
  }
}
if (process.argv[1] === '-' || (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href)) {
  try {
    await main(process.argv[2], process.argv[3]);
  } catch (error) {
    const reason = /^HTTP [0-9]{3}$/.test(error.message) ? error.message : 'check failed';
    console.error('Media check stopped at ' + stage + ' (' + reason + ').');
    process.exitCode = 1;
  }
}
