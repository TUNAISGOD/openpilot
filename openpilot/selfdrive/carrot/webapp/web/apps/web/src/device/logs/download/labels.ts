import type { Locale } from '@/shared/lib/shell-copy';

const ko = {
  title: '선택 다운로드', save: '다운로드', file: (name: string) => `${name} 다운로드`, cancel: '취소', types: '파일 종류', single: '개별 파일',
  front: '전방 영상', wide: '광각 영상', rlog: '전체 로그', driver: '운전자 영상', video: '저용량 영상', qlog: '요약 로그',
  files: (n: number) => `파일 ${n}개`,
  missing: (n: number) => `${n}개 구간에 파일이 없습니다.`,
  choose: '파일 종류를 선택하세요.', none: '선택한 종류의 파일이 없습니다.',
  error: '다운로드할 파일을 확인하지 못했습니다.',
  blackbox: '블랙박스 모드 다운로드', camera: '카메라', fcamera: '전방 고화질', ecamera: '전방 광각',
  position: '날짜·시각 위치', bottom_right: '우측 하단', top_right: '우측 상단', top_left: '좌측 상단',
  explain: '주차 중에만 변환할 수 있습니다. MP4 사본에 한국 날짜와 시각(KST)이 새겨지며 원본은 그대로 유지됩니다.',
  back: '원본 다운로드로', convert: 'MP4 변환', working: '변환 중입니다. 시동을 켜거나 창을 닫으면 중단됩니다.',
  ready: 'MP4 저장', parked: '주차 상태에서만 블랙박스 워터마크 변환이 가능합니다',
  busy: '다른 블랙박스 영상이 변환 또는 다운로드 중입니다.', clock: '녹화 시각을 확인할 수 없습니다. 구간 로그와 카메라 기록을 확인하세요.',
  noCamera: '이 구간에는 전방 고화질 또는 광각 HEVC 원본이 없습니다.', failed: '변환하지 못했습니다. 원본은 일반 다운로드에서 받을 수 있습니다.',
};

type Labels = typeof ko;

const en: Labels = {
  title: 'Download selected', save: 'Download', file: name => `Download ${name}`, cancel: 'Cancel', types: 'File types', single: 'Individual files',
  front: 'Front camera', wide: 'Wide camera', rlog: 'Full log', driver: 'Driver camera', video: 'Low-resolution video', qlog: 'Reduced log',
  files: n => n === 1 ? '1 file' : `${n} files`,
  missing: n => n === 1 ? 'Missing in 1 segment.' : `Missing in ${n} segments.`,
  choose: 'Choose a file type.', none: 'No files available for the selected types.',
  error: 'Could not check which files are available.',
  blackbox: 'Blackbox mode download', camera: 'Camera', fcamera: 'Front (high resolution)', ecamera: 'Front (wide)',
  position: 'Date and time position', bottom_right: 'Bottom right', top_right: 'Top right', top_left: 'Top left',
  explain: 'Convert while parked. The Korean date and time (KST) are burned into an MP4 copy. The original stays unchanged.',
  back: 'Original downloads', convert: 'Convert to MP4', working: 'Converting. Starting the car or closing this dialog cancels the export.',
  ready: 'Save MP4', parked: 'Park the car and turn off the ignition to convert a blackbox video.',
  busy: 'Another blackbox video is being converted or downloaded.', clock: 'Recording time unavailable. Check the segment log and camera index.',
  noCamera: 'No front or wide HEVC recording in this segment.', failed: 'Conversion failed. You can still download the original.',
};

const zh: Labels = {
  title: '下载所选', save: '下载', file: name => `下载 ${name}`, cancel: '取消', types: '文件类型', single: '单个文件',
  front: '前方视频', wide: '广角视频', rlog: '完整日志', driver: '驾驶员视频', video: '低分辨率视频', qlog: '精简日志',
  files: n => `${n} 个文件`,
  missing: n => `${n} 个片段缺少文件。`,
  choose: '请选择文件类型。', none: '所选类型没有可用文件。',
  error: '无法确认可下载的文件。',
  blackbox: '行车记录仪模式下载', camera: '摄像头', fcamera: '前方高清', ecamera: '前方广角',
  position: '日期和时间位置', bottom_right: '右下角', top_right: '右上角', top_left: '左上角',
  explain: '仅可在停车熄火时转换。韩国日期和时间（KST）会永久显示在 MP4 副本上，原文件保持不变。',
  back: '返回原文件下载', convert: '转换为 MP4', working: '正在转换。启动车辆或关闭窗口将取消转换。',
  ready: '保存 MP4', parked: '请停车熄火后再转换行车记录仪视频。',
  busy: '另一个视频正在转换或下载。', clock: '无法确认录制时间。请检查片段日志和摄像头记录。',
  noCamera: '此片段没有前方高清或广角 HEVC 录像。', failed: '转换失败。仍可下载原文件。',
};

export const downloadLabels: Record<Locale, Labels> = { ko, en, 'zh-Hans': zh };
