################################################################################
#
# mmdvmcal
#
################################################################################

MMDVMCAL_VERSION = $(call qstrip,$(BR2_PACKAGE_MMDVMCAL_VERSION))
MMDVMCAL_SITE = $(call github,g4klx,MMDVMCal,$(MMDVMCAL_VERSION))
MMDVMCAL_LICENSE = GPL-2.0
MMDVMCAL_LICENSE_FILES = LICENCE

define MMDVMCAL_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D) \
		CXX="$(TARGET_CXX)" LD="$(TARGET_CXX)" \
		CXXFLAGS="$(TARGET_CXXFLAGS) -O2 -Wall -std=c++17" \
		LDFLAGS="$(TARGET_LDFLAGS)" MMDVMCal
endef

define MMDVMCAL_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/MMDVMCal $(TARGET_DIR)/usr/bin/MMDVMCal
endef

$(eval $(generic-package))
