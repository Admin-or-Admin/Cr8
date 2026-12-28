#include "window.h"

int main(int argc, char **argv) {
    QApplication app(argc, argv);
    QApplication::setOrganizationName("BetterDocker"); // where the window remembers its size
    QApplication::setApplicationName("BetterDocker");
    QGuiApplication::setDesktopFileName("betterdocker");
#ifdef Q_OS_MACOS
    // Opened from Finder or the Dock, nothing has started the service yet. This does, and is harmless when it runs.
    if (!qEnvironmentVariableIsSet("BD_SOCKET")) {
        QProcess::startDetached(QDir(QCoreApplication::applicationDirPath()).absoluteFilePath("../../../../bd"), {"engine", "status"});
    }
#endif
    Window window;
    window.show();
    return app.exec();
}
