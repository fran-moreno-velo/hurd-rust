/* Imprime los números de ioctl OSS tal como los compila este sistema y el id de
   mensaje Mach en que los convierte glibc en el Hurd.
     cc -o oss_ids tools/oss_ids.c && ./oss_ids  */
#include <stdio.h>
#include <sys/ioctl.h>
#include <sys/soundcard.h>

static void show(const char *name, unsigned long req)
{
  unsigned int r = (unsigned int) req;
  unsigned int group = 'f' + ((r >> 7) & 0xf), cmd = r & 0x7f;
  unsigned int inout = (r >> 30) & 3, type = (r >> 11) & 0x7ffff;
  unsigned int msgid = 100000 + (group - 'f') * 4000 + (cmd >= 100 ? 100 : 0) + cmd;
  printf ("%-26s %#010x grupo '%c' orden %3u inout %u tipo %#07x -> msgid %u\n",
          name, r, group, cmd, inout, type, msgid);
}
#define S(x) show (#x, x)

int main (void)
{
  S (SNDCTL_DSP_RESET); S (SNDCTL_DSP_SYNC); S (SNDCTL_DSP_POST);
  S (SNDCTL_DSP_SPEED); S (SNDCTL_DSP_STEREO); S (SNDCTL_DSP_GETBLKSIZE);
  S (SNDCTL_DSP_SETFMT); S (SNDCTL_DSP_GETFMTS); S (SNDCTL_DSP_CHANNELS);
  S (SNDCTL_DSP_SETFRAGMENT); S (SNDCTL_DSP_GETOSPACE); S (SNDCTL_DSP_GETCAPS);
  S (SNDCTL_DSP_NONBLOCK); S (SNDCTL_DSP_GETODELAY); S (SNDCTL_DSP_GETOPTR);
  S (SNDCTL_DSP_SETTRIGGER); S (SOUND_PCM_READ_RATE); S (SOUND_PCM_READ_CHANNELS);
#ifdef OSS_GETVERSION
  S (OSS_GETVERSION);
#endif
  S (SOUND_MIXER_READ_VOLUME); S (SOUND_MIXER_WRITE_VOLUME);
  S (SOUND_MIXER_READ_PCM); S (SOUND_MIXER_WRITE_PCM);
  S (SOUND_MIXER_READ_DEVMASK);
  printf ("sizeof(audio_buf_info) = %zu, sizeof(count_info) = %zu\n",
          sizeof (audio_buf_info), sizeof (count_info));
  return 0;
}
