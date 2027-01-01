#include "i18n.h"

#include <QtCore/QCoreApplication>
#include <QtCore/QLocale>
#include <QtCore/QSettings>
#include <QtCore/QTranslator>

bool hyperbox_app_install_translation(rust::Slice<const std::uint8_t> data, const QString &name)
{
    auto *translator = new QTranslator(QCoreApplication::instance());
    if (!translator->load(data.data(), int(data.size()))
        || !QCoreApplication::installTranslator(translator)) {
        delete translator;
        return false;
    }
    // Dates and numbers follow the texts. A system in the same language keeps its own region: a
    // person in Mexico reads the Spanish pack with Mexican dates.
    const QLocale locale(name);
    const QLocale system = QLocale::system();
    if (system.language() != locale.language() || system.script() != locale.script())
        QLocale::setDefault(locale);
    return true;
}

rust::String hyperbox_app_language_setting(const QString &settingsFile)
{
    const QSettings settings(settingsFile, QSettings::IniFormat);
    return rust::String(settings.value(QStringLiteral("appearance/language")).toString().toStdString());
}
