//-----------------------------------------------------------------------------
// Factory for the audio-correctness probe.
//-----------------------------------------------------------------------------

#include "probecontroller.h"
#include "probeids.h"
#include "probeprocessor.h"
#include "version.h"

#include "public.sdk/source/main/pluginfactory.h"

#define stringPluginName "AudioProbe"

namespace {

/// The SDK's factory, except that `kMisbehaveFactoryInfoFails` makes
/// `getFactoryInfo` refuse.
class ProbeFactory : public Steinberg::CPluginFactory
{
public:
	using CPluginFactory::CPluginFactory;

	Steinberg::tresult PLUGIN_API getFactoryInfo (Steinberg::PFactoryInfo* info) SMTG_OVERRIDE
	{
		if (Steinberg::Vst::probeMisbehaviour () == Steinberg::Vst::kMisbehaveFactoryInfoFails)
			return Steinberg::kResultFalse;
		return CPluginFactory::getFactoryInfo (info);
	}
};

} // namespace

BEGIN_FACTORY_CLASS (ProbeFactory, stringCompanyName, stringCompanyWeb, stringCompanyEmail,
                     Steinberg::Vst::kDefaultFactoryFlags)

DEF_CLASS2 (INLINE_UID_FROM_FUID (Steinberg::Vst::AudioProbeProcessorUID),
            PClassInfo::kManyInstances,
            kVstAudioEffectClass,
            stringPluginName,
            Steinberg::Vst::kDistributable,
            "Fx",
            FULL_VERSION_STR,
            kVstVersionString,
            Steinberg::Vst::AudioProbeProcessor::createInstance)

DEF_CLASS2 (INLINE_UID_FROM_FUID (Steinberg::Vst::AudioProbeControllerUID),
            PClassInfo::kManyInstances,
            kVstComponentControllerClass,
            stringPluginName "Controller",
            0,
            "",
            FULL_VERSION_STR,
            kVstVersionString,
            Steinberg::Vst::AudioProbeController::createInstance)

END_FACTORY
