################################################################################
#
# nxdngateway
#
################################################################################

NXDNGATEWAY_VERSION = $(call qstrip,$(BR2_PACKAGE_NXDNGATEWAY_VERSION))
NXDNGATEWAY_SITE = $(call github,g4klx,NXDNClients,$(NXDNGATEWAY_VERSION))
NXDNGATEWAY_LICENSE = GPL-2.0
NXDNGATEWAY_LICENSE_FILES = LICENCE
NXDNGATEWAY_DEPENDENCIES = mosquitto json-for-modern-cpp

define NXDNGATEWAY_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D)/NXDNGateway \
		CC="$(TARGET_CC)" CXX="$(TARGET_CXX)" \
		CFLAGS="$(TARGET_CXXFLAGS) $(TARGET_LDFLAGS) -Wall -std=c++17 -MMD -MD -pthread" \
		NXDNGateway
endef

# NXDN.csv is the callsign lookup the gateway reads at start.
define NXDNGATEWAY_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/NXDNGateway/NXDNGateway $(TARGET_DIR)/usr/bin/NXDNGateway
	$(INSTALL) -D -m 0644 $(@D)/NXDNGateway/NXDN.csv $(TARGET_DIR)/usr/share/nxdngateway/NXDN.csv
endef

$(eval $(generic-package))
