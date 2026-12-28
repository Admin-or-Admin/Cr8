#include "window.h"

int main(int argc, char **argv) {
    QApplication app(argc, argv);
    QApplication::setOrganizationName("BetterDocker"); // where the window remembers its size
    QApplication::setApplicationName("BetterDocker");
    QGuiApplication::setDesktopFileName("betterdocker");
    Window window;
    window.show();
    return app.exec();
}
