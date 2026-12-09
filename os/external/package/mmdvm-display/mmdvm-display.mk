################################################################################
#
# mmdvm-display
#
################################################################################

# Commit comes from BR2_PACKAGE_MMDVM_DISPLAY_VERSION (Config.in default, or the admin UI).
MMDVM_DISPLAY_VERSION = $(call qstrip,$(BR2_PACKAGE_MMDVM_DISPLAY_VERSION))
MMDVM_DISPLAY_SITE = $(call github,g4klx,MMDVM-Display,$(MMDVM_DISPLAY_VERSION))
MMDVM_DISPLAY_LICENSE = GPL-2.0
MMDVM_DISPLAY_LICENSE_FILES = LICENCE
MMDVM_DISPLAY_DEPENDENCIES = mosquitto

define MMDVM_DISPLAY_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D) \
		CC="$(TARGET_CC)" CXX="$(TARGET_CXX)" \
		CFLAGS="$(TARGET_CXXFLAGS) -Wall -std=c++17 -Wno-psabi -pthread -MMD -MD" \
		LDFLAGS="$(TARGET_LDFLAGS)" MMDVM-Display
endef

define MMDVM_DISPLAY_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/MMDVM-Display $(TARGET_DIR)/usr/bin/MMDVM-Display
endef

$(eval $(generic-package))
