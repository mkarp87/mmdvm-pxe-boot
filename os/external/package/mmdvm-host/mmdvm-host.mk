################################################################################
#
# mmdvm-host
#
################################################################################

# Commit comes from BR2_PACKAGE_MMDVM_HOST_VERSION (Config.in default, or the admin UI).
MMDVM_HOST_VERSION = $(call qstrip,$(BR2_PACKAGE_MMDVM_HOST_VERSION))
MMDVM_HOST_SITE = $(call github,g4klx,MMDVMHost,$(MMDVM_HOST_VERSION))
MMDVM_HOST_LICENSE = GPL-2.0
MMDVM_HOST_LICENSE_FILES = LICENCE
MMDVM_HOST_DEPENDENCIES = mosquitto json-for-modern-cpp

define MMDVM_HOST_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D) \
		CC="$(TARGET_CC)" CXX="$(TARGET_CXX)" \
		CFLAGS="$(TARGET_CXXFLAGS) -Wall -std=c++17 -Wno-psabi -pthread -MMD -MD" \
		LDFLAGS="$(TARGET_LDFLAGS)" MMDVM-Host
endef

define MMDVM_HOST_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/MMDVM-Host $(TARGET_DIR)/usr/bin/MMDVM-Host
	$(INSTALL) -D -m 0644 $(@D)/RSSI.dat $(TARGET_DIR)/usr/share/dmrboot/RSSI.dat
endef

$(eval $(generic-package))
