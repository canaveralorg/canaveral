// Native helpers without a derived capability surface. Their coverage rows name
// the commands that each job must run.
const unix = ['ubuntu-24.04', 'macos-15'];
export const runners = {
  'core/boot-bundle': unix,
  'core/sdk': unix,
  'core/apple-native': unix,
  'core/mobile-native': unix,
  'core/swift-package': ['macos-26'],
  'core/linux-agent': ['ubuntu-24.04-arm'],
  'core/tools': ['ubuntu-24.04'],
};
