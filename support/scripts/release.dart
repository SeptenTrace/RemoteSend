import 'dart:io';

/// Keeps the app, both CLI packages and the native installers on the same release.
///
/// Usage: fvm dart run release.dart 0.1.1+2
void main(List<String> args) {
  if (args.length != 1) {
    print('Usage: fvm dart run release.dart <version>+<build>');
    exit(1);
  }

  final match = RegExp(r'^(\d+\.\d+\.\d+)\+(\d+)$').firstMatch(args.first);
  if (match == null) {
    print('Invalid version "${args.first}", expected e.g. 0.1.1+2');
    exit(1);
  }
  final version = match.group(1)!;
  final build = int.parse(match.group(2)!);

  final root = File(Platform.script.toFilePath()).parent.parent.parent.path;

  _replace(
    file: '$root/app/pubspec.yaml',
    pattern: r'^version: .+$',
    replacement: 'version: $version+$build',
  );
  for (final (directory, package) in [
    ('cli', 'localsend-cli'),
    ('packages/remotesend', 'remotesend'),
  ]) {
    _replace(
      file: '$root/$directory/Cargo.toml',
      pattern: r'^version = ".+"$',
      replacement: 'version = "$version"',
    );
    _replace(
      file: '$root/Cargo.lock',
      pattern: 'name = "$package"\nversion = ".+"',
      replacement: 'name = "$package"\nversion = "$version"',
    );
  }
  _replace(
    file: '$root/support/scripts/compile_windows_exe-inno.iss',
    pattern: r'^#define MyAppVersion ".+"$',
    replacement: '#define MyAppVersion "$version"',
  );
  _replace(
    file: '$root/support/build/msix/content/AppxManifest.xml',
    pattern: r'(?<= )Version="[0-9.]+"',
    replacement: 'Version="$version.0"',
  );
  _replace(
    file: '$root/support/build/appimage/AppImageBuilder_x86_64.yml',
    pattern: r'^    version: .+$',
    replacement: '    version: $version',
  );
  _replace(
    file: '$root/support/build/appimage/AppImageBuilder_arm_64.yml',
    pattern: r'^    version: .+$',
    replacement: '    version: $version',
  );

  print('Updated to $version+$build');
}

void _replace({
  required String file,
  required String pattern,
  required String replacement,
}) {
  final regex = RegExp(pattern, multiLine: true);
  final content = File(file).readAsStringSync();
  if (!regex.hasMatch(content)) {
    print('Pattern not found in $file');
    exit(1);
  }
  File(file).writeAsStringSync(content.replaceFirst(regex, replacement));
  print('$file: $replacement');
}
