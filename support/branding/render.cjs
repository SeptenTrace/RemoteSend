// Regenerate from the repository root with Node 20 or newer:
// npm install --no-save --prefix /tmp/rs-icons @resvg/resvg-js@2.6.2 pngjs@7.0.0
// NODE_PATH=/tmp/rs-icons/node_modules node support/branding/render.cjs
const { Resvg } = require('@resvg/resvg-js');
const { PNG } = require('pngjs');
const { readFileSync: read, writeFileSync: write, readdirSync: list } = require('node:fs');

const source = read('support/branding/remotesend.svg', 'utf8');
const tile = source.match(/<rect id="tile" [^>]+\/>/)[0];
const plain = source.replace(tile, '');
const full = source.replace('rx="22"', 'rx="0"');
const monochrome = (color) => plain.replaceAll('#fff', color).replaceAll('#88f5ea', color);
const scale = (svg, amount) => svg.replace('<g id="transfer"',
  `<g id="transfer" transform="translate(${48 * (1 - amount)} ${48 * (1 - amount)}) scale(${amount})"`);
const png = (svg, width) => new Resvg(svg, { font: { loadSystemFonts: svg.includes('<text') }, fitTo: { mode: 'width', value: width } }).render().asPng();
const pngWidth = path => read(path).readUInt32BE(16);
function renderSet(directory, svg, rgb = false) {
  for (const file of list(directory).filter(f => f.endsWith('.png'))) {
    const path = directory + '/' + file;
    const rendered = png(svg, pngWidth(path));
    write(path, rgb ? PNG.sync.write(PNG.sync.read(rendered), { colorType: 2 }) : rendered);
  }
}

const android = 'app/android/app/src/main/res';
for (const dir of list(android).filter(d => d.startsWith('mipmap-'))) {
  for (const file of list(android + '/' + dir).filter(f => f.endsWith('.png'))) {
    const path = android + '/' + dir + '/' + file;
    const svg = {
      'ic_launcher.png': source,
      'ic_launcher_round.png': source.replace('rx="22"', 'rx="48"'),
      'ic_launcher_foreground.png': scale(plain, .68),
      'ic_launcher_monochrome.png': scale(monochrome('#fff'), .68),
      'ic_launcher_quicktile_foreground.png': scale(monochrome('#fff'), 1.17),
    }[file];
    write(path, png(svg, pngWidth(path)));
  }
}
const banner = full.replace('width="512" height="512" viewBox="0 0 96 96"', 'width="320" height="180" viewBox="0 0 320 180"')
  .replace('width="96" height="96"', 'width="320" height="180"')
  .replace('<g id="transfer"', '<g id="transfer" transform="translate(112 18)"')
  .replace('</svg>', '<text font-family="Helvetica" font-size="26" font-weight="700" x="160" y="141" text-anchor="middle" fill="white">RemoteSend</text></svg>');
write(android + '/drawable/banner.png', png(banner, 320));

const apple = 'app/macos/Runner/Assets.xcassets';
const mac = source.replace('viewBox="0 0 96 96"', 'viewBox="-10 -10 116 116"');
const dock = (color, path) => mac.replace('</svg>', `<circle cx="85" cy="84" r="17" fill="${color}" stroke="white" stroke-width="3"/>
  <path d="${path}" stroke="white" fill="none" stroke-linecap="round" stroke-linejoin="round" stroke-width="4"/></svg>`);
renderSet(apple + '/AppIcon.appiconset', mac);
renderSet(apple + '/AppIconWithErrorMark.imageset', dock('#cc2941', 'M79 78L91 90M79 90L91 78'));
renderSet(apple + '/AppIconWithSuccessMark.imageset', dock('#058754', 'M77 84L83 90L93 78'));
renderSet(apple + '/StatusBarItemIcon.imageset', scale(monochrome('#000'), 1.24));
renderSet('app/ios/Runner/Assets.xcassets/AppIcon.appiconset', full, true);

const icnsBlock = (name, data) => {
  const header = Buffer.alloc(8);
  header.write(name);
  header.writeUInt32BE(8 + data.length, 4);
  return Buffer.concat([header, data]);
};
const sizes = { icp4: 16, icp5: 32, icp6: 64, ic07: 128, ic08: 256, ic09: 512, ic10: 1024, ic11: 32, ic12: 64, ic13: 256, ic14: 512 };
const icns = Object.entries(sizes).map(([name, pixels]) => icnsBlock(name, png(mac, pixels)));
write('app/macos/ShareExtension/icon.icns', icnsBlock('icns', Buffer.concat(icns)));

for (const file of list('app/assets/img').filter(f => f.endsWith('.png'))) {
  const path = 'app/assets/img/' + file;
  const color = file.includes('white') ? '#fff' : file.includes('black') ? '#000' : '#2452d6';
  write(path, png(scale(monochrome(color), 1.12), pngWidth(path)));
}
const layers = [256, 128, 64, 48, 32, 16].map(n => png(source, n));
const header = Buffer.alloc(6 + layers.length * 16);
header.writeUInt16LE(1, 2);
header.writeUInt16LE(layers.length, 4);
let offset = header.length;
layers.forEach((data, i) => {
  const start = 6 + 16 * i;
  header[start] = header[start + 1] = data.readUInt32BE(16) % 256;
  header.writeUInt16LE(1, start + 4);
  header.writeUInt16LE(32, start + 6);
  header.writeUInt32LE(data.length, start + 8);
  header.writeUInt32LE(offset, start + 12);
  offset += data.length;
});
for (const ico of ['app/assets/img/logo.ico', 'app/assets/packaging/logo.ico', 'app/windows/runner/resources/app_icon.ico']) {
  write(ico, Buffer.concat([header, ...layers]));
}

// Preserve the existing platform-specific target dimensions. Windows wide
// tiles and splash screens center the mark without stretching it.
for (const file of list('support/build/msix/content/Images').filter(f => f.endsWith('.png'))) {
  const path = 'support/build/msix/content/Images/' + file;
  const bytes = read(path);
  const width = bytes.readUInt32BE(16);
  const height = bytes.readUInt32BE(20);
  const svg = file.startsWith('BadgeLogo') ? monochrome('#fff') : source;
  write(path, png(svg.replace('width="512" height="512"', `width="${width}" height="${height}"`), width));
}
