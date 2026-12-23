// Native helpers without a derived capability surface.
const unix = ['ubuntu-24.04', 'macos-15'];
export const rustRuns = [{
  job: 'core/mobile-native',
  command: "cargo test -p 'canaveral-mobile*' --locked",
  inventoryCommand: 'cargo test -p canaveral-mobile --locked',
  targets: ['canaveral_mobile', 'android', 'ios'],
  platformJob: true,
}];

export const runners = {
  'core/boot-bundle': unix,
  'core/apple-native': unix,
  'core/mobile-native': unix,
  'core/swift-package': ['macos-26'],
  'core/linux-agent': ['ubuntu-24.04-arm'],
  'core/tools': ['ubuntu-24.04'],
};
