import 'package:flutter_test/flutter_test.dart';
import 'package:localsend_app/config/brand.dart';
import 'package:localsend_app/gen/strings.g.dart';
import 'package:localsend_app/util/native/platform_check.dart';

void main() {
  test('the fork does not initialize upstream billing', () {
    expect(checkPlatformSupportPayment(), isFalse);
  });

  test('localized interface labels use the fork name while crediting upstream', () async {
    final previous = LocaleSettings.currentLocale;
    addTearDown(() async => LocaleSettings.setLocale(previous));
    for (final locale in [AppLocale.en, AppLocale.zhCn, AppLocale.bn]) {
      await LocaleSettings.setLocale(locale);
      expect(brandedLabel(t.appName), appBrand);
      expect(brandedLabel(t.aboutPage.title), isNot(contains('LocalSend')));
      expect(brandedLabel(t.tray.close), isNot(contains('LocalSend')));
      expect(projectSummary, contains('LocalSend'));
      expect(projectSummary, contains(appBrand));
      expect(privacySummary, contains('HTTP'));
    }
  });
}
