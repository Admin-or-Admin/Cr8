#include "window.h"

int main(int argc, char **argv) {
    QApplication app(argc, argv);
    QApplication::setOrganizationName("Cr8"); // where the window remembers its size
    QApplication::setApplicationName("Cr8");
    QGuiApplication::setDesktopFileName("cr8");
#ifdef Q_OS_MACOS
    // Opened from Finder or the Dock, nothing has started the service yet. This does, and is harmless when it runs.
    if (!qEnvironmentVariableIsSet("CR8_SOCKET")) {
        QProcess::startDetached(QDir(QCoreApplication::applicationDirPath()).absoluteFilePath("../../../../cr8"), {"engine", "status"});
    }
#endif
    Window window;
    window.show();
    return app.exec();
}
