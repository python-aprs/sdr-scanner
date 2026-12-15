import numpy as np

from winlink_gw import cms
from winlink_gw.modem import Resampler


def test_challenge_response_byte_orders():
    # wl2k-go's secureLoginResponse for these inputs.
    # wl2k-go's fbb/secure_test.go vectors
    assert cms.challenge_response("23753528", "FOOBAR", "wl2k") == "72768415"
    assert cms.challenge_response("23753528", "FooBar", "wl2k") == "95074758"
    rmsgw = cms.challenge_response("23753528", "FOOBAR", "rmsgw")
    assert len(rmsgw) == 8 and rmsgw.isdigit() and rmsgw != "72768415"


def test_resampler_round_trip():
    """8 kHz -> 24 kHz -> 8 kHz keeps an AFSK tone and adds nothing else."""
    t = np.arange(8000) / 8000
    x = 10000 * np.sin(2 * np.pi * 1200 * t)
    up, down = Resampler(up=3), Resampler(down=3)
    y = np.concatenate([down(up(x[i : i + 160])) for i in range(0, 8000, 160)])[400:]
    t = t[400:]
    basis = np.stack([np.sin(2 * np.pi * 1200 * t), np.cos(2 * np.pi * 1200 * t)], 1)
    coef, *_ = np.linalg.lstsq(basis, y, rcond=None)
    residual = y - basis @ coef
    assert abs(np.hypot(*coef) - 10000) < 300
    assert np.sqrt(np.mean(residual**2)) < 100
