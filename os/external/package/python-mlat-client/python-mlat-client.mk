################################################################################
#
# python-mlat-client
#
################################################################################

PYTHON_MLAT_CLIENT_VERSION = fe70767be859100176983b948140046b6ecdd34a
PYTHON_MLAT_CLIENT_SITE = $(call github,mutability,mlat-client,$(PYTHON_MLAT_CLIENT_VERSION))
PYTHON_MLAT_CLIENT_LICENSE = GPL-3.0+
PYTHON_MLAT_CLIENT_LICENSE_FILES = COPYING
PYTHON_MLAT_CLIENT_SETUP_TYPE = setuptools
PYTHON_MLAT_CLIENT_DEPENDENCIES = python-pyasyncore

define PYTHON_MLAT_CLIENT_HELPER_LINK
	mkdir -p $(TARGET_DIR)/usr/lib/piaware/helpers
	ln -sf /usr/bin/fa-mlat-client $(TARGET_DIR)/usr/lib/piaware/helpers/fa-mlat-client
endef
PYTHON_MLAT_CLIENT_POST_INSTALL_TARGET_HOOKS += PYTHON_MLAT_CLIENT_HELPER_LINK

$(eval $(python-package))
