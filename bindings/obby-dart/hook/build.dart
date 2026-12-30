import 'dart:io';

import 'package:code_assets/code_assets.dart';
import 'package:hooks/hooks.dart';
import 'package:native_toolchain_rust/native_toolchain_rust.dart';

const _assetName = 'src/bindings.dart';

void main(List<String> args) => build(args, (input, output) async {
  if (!input.config.buildCodeAssets) return;
  final code = input.config.code;
  final target = [
    code.targetOS,
    code.targetArchitecture,
    if (code.targetOS == OS.iOS) code.iOS.targetSdk,
  ].join('-');
  final library = File.fromUri(
    input.packageRoot.resolve('prebuilt/$target/${code.targetOS.dylibFileName('obby_ffi')}'),
  );
  if (library.existsSync()) {
    output.dependencies.add(library.uri);
    output.assets.code.add(
      CodeAsset(
        package: input.packageName,
        name: _assetName,
        linkMode: DynamicLoadingBundled(),
        file: library.uri,
      ),
    );
    return;
  }
  if (!Directory.fromUri(input.packageRoot.resolve('../obby-ffi')).existsSync()) {
    throw BuildError(message: 'obby_client has no library for $target');
  }
  await const RustBuilder(
    assetName: _assetName,
    cratePath: '../obby-ffi',
    extraCargoEnvironmentVariables: {'IPHONEOS_DEPLOYMENT_TARGET': '13.0'},
  ).run(input: input, output: output);
});
