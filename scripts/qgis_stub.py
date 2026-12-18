"""A stand-in for the `qgis` package, for tests that need real Qt widgets.

Only for the tests. It maps `qgis.PyQt` to the PyQt binding that is
installed, so the plugin's Qt code runs on real Qt 5 or Qt 6 with an event
loop. `qgis.core` and `qgis.gui` are mocks: they accept every call and check
no QGIS API. A test that needs a QGIS object with behaviour sets it on the
mock.

Run the Qt tests with one of:

    QT_QPA_PLATFORM=offscreen uvx --with PyQt6 python -m unittest discover -s scripts -p 'test_qgis_*.py'
    QT_QPA_PLATFORM=offscreen uvx --with PyQt5 python -m unittest discover -s scripts -p 'test_qgis_*.py'

Without a Qt binding `install()` returns None and the tests skip.
"""

import importlib
import os
import sys
import tempfile
import time
import types
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[1]
QT_MODULES = ("QtCore", "QtGui", "QtWidgets")

_installed = None


def find_binding():
    """The name of the installed binding, `PyQt6` or `PyQt5`, or None."""
    wanted = os.environ.get("NETWEEVIL_TEST_QT")
    for name in [wanted] if wanted else ["PyQt6", "PyQt5"]:
        try:
            importlib.import_module("{}.QtWidgets".format(name))
        except Exception:
            continue
        return name
    return None


class _GuiModule(types.ModuleType):
    """`qgis.gui`: real widgets where a layout needs one, mocks for the rest."""

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        value = mock.MagicMock(name="qgis.gui.{}".format(name))
        setattr(self, name, value)
        return value


def install():
    """Put the stand-in into `sys.modules`. Returns the binding name or None."""
    global _installed
    if _installed is not None:
        return _installed
    binding = find_binding()
    if binding is None:
        return None
    os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
    # QSettings of the tests must not read or write the settings of the user.
    os.environ["XDG_CONFIG_HOME"] = tempfile.mkdtemp(prefix="nw-qt-settings-")

    qgis = types.ModuleType("qgis")
    pyqt = types.ModuleType("qgis.PyQt")
    qgis.PyQt = pyqt
    sys.modules["qgis"] = qgis
    sys.modules["qgis.PyQt"] = pyqt
    for name in QT_MODULES:
        module = importlib.import_module("{}.{}".format(binding, name))
        setattr(pyqt, name, module)
        sys.modules["qgis.PyQt.{}".format(name)] = module

    core = mock.MagicMock(name="qgis.core")
    qgis.core = core
    sys.modules["qgis.core"] = core

    widgets = pyqt.QtWidgets
    signal = pyqt.QtCore.pyqtSignal

    class QgsMapLayerComboBox(widgets.QComboBox):
        """A combo box with the methods the plugin calls. It has no layers."""

        layerChanged = signal(object)

        def __init__(self, *args):
            super().__init__(*args)
            self.filters = None
            self.additional_layers = []
            self.layer = None

        def setFilters(self, filters):
            self.filters = filters

        def currentLayer(self):
            return self.layer

        def setLayer(self, layer):
            self.layer = layer
            self.layerChanged.emit(layer)

        def setAdditionalLayers(self, layers):
            self.additional_layers = list(layers)

        def additionalLayers(self):
            return list(self.additional_layers)

        def setAllowEmptyLayer(self, *_args):
            pass

        def setExceptedLayerList(self, *_args):
            pass

    gui = _GuiModule("qgis.gui")
    gui.QgsMapLayerComboBox = QgsMapLayerComboBox
    qgis.gui = gui
    sys.modules["qgis.gui"] = gui

    if str(REPO / "qgis_plugin") not in sys.path:
        sys.path.insert(0, str(REPO / "qgis_plugin"))
    _installed = binding
    return binding


def application():
    """The one QApplication of the test process."""
    from qgis.PyQt.QtWidgets import QApplication

    return QApplication.instance() or QApplication(["netweevil-tests"])


def spin(condition, timeout_s=20.0):
    """Run the event loop until `condition()` is true. Returns False on a timeout."""
    app = application()
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        app.processEvents()
        if condition():
            return True
        time.sleep(0.005)
    return False


def spin_for(seconds):
    """Run the event loop for a fixed time."""
    spin(lambda: False, seconds)


class Iface:
    """The part of `QgisInterface` that the dock uses."""

    def __init__(self):
        from qgis.PyQt.QtWidgets import QMainWindow

        self.window = QMainWindow()
        self.canvas = mock.MagicMock(name="mapCanvas")
        self.bar = mock.MagicMock(name="messageBar")
        # The layer that is active in the layer tree. A test sets it.
        self.active_layer = None

    def mainWindow(self):
        return self.window

    def activeLayer(self):
        return self.active_layer

    def mapCanvas(self):
        return self.canvas

    def messageBar(self):
        return self.bar

    def alerts(self):
        """The texts that the dock pushed to the message bar."""
        return [call.args[1] for call in self.bar.pushMessage.call_args_list]
