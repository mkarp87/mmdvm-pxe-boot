################################################################################
#
# dstargateway
#
################################################################################

DSTARGATEWAY_VERSION = $(call qstrip,$(BR2_PACKAGE_DSTARGATEWAY_VERSION))
DSTARGATEWAY_SITE = $(call github,g4klx,DStarGateway,$(DSTARGATEWAY_VERSION))
DSTARGATEWAY_LICENSE = GPL-2.0
DSTARGATEWAY_LICENSE_FILES = LICENSE
DSTARGATEWAY_DEPENDENCIES = boost mosquitto json-for-modern-cpp

# The top-level Makefile sets its own CPPFLAGS and LDFLAGS (including
# -lmosquitto); only the compilers are overridden, and the cross compiler
# already points at the staging sysroot.
define DSTARGATEWAY_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D) \
		CC="$(TARGET_CC)" CXX="$(TARGET_CXX)" \
		DStarGateway/dstargateway
endef

# The reference list shipped with the sources; the gateway keeps the
# downloaded copies next to its config in RAM.
define DSTARGATEWAY_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/DStarGateway/dstargateway $(TARGET_DIR)/usr/bin/dstargateway
	$(INSTALL) -D -m 0644 $(@D)/Data/DStar_Hosts.json $(TARGET_DIR)/usr/share/dstargateway.d/DStar_Hosts.json
endef

$(eval $(generic-package))
